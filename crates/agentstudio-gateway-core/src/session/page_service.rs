//! The one page path and the one search path (`M14`, `R30`, `R34`-`R37`): every screen page
//! goes through the shared read slots, the derived copy and the whole-message assembler, and
//! every search goes through the same slots.

use std::sync::Arc;

use agentstudio_gateway_contract::{
    local_gateway_wire::RESPONSE_BYTES,
    observation_records::RawRouterItem,
    session_contract::SessionRef,
    session_read_wire::{
        AssembledPage, DecimalPosition, GatewayCounters, MessageGroup, PageEdge, PageSelector,
        ReadPageArguments, ReadPageReply, SearchArguments, SearchReply, SearchScope,
        SessionPosition, StartAgainReason,
    },
};
use tokio_util::sync::CancellationToken;

use super::{
    around_window::{AroundOutcome, assemble_around},
    copy_cache::{CompletedRead, CopyLimits, CopyTicket, InFlightCharge, SessionCopyCache},
    gateway_meter::{GatewayMeter, ReadSlots, SourceReadGuard},
    gateway_scope::GatewayScope,
    message_assembler::{
        ASSEMBLY_BYTES_CANDIDATE, AssembledMessages, AssemblyGoal, AssemblyLimits, AssemblyOutcome,
        MessageAssembler,
    },
    router_item_view::ViewedItem,
    session_source::{
        SessionSource, SessionSourceError, SourcePage, SourcePageOutcome, SourcePageRequest,
        SourcePageSelector, SourceReadError, SourceSearchRequest,
    },
};

/// Items asked of the source per read while assembling.
const SOURCE_ITEMS_PER_READ: u32 = 64;
/// The tool envelope carries the page twice (text and structured content) and the text copy
/// escapes quotes, so a page's items may take at most a third of the response budget.
const REPLY_ITEM_BYTES: u64 = (RESPONSE_BYTES as u64 - 64 * 1024) / 3;

/// The bounds the page path runs under: the derived copy's (`A22`/`A23`) and the most item
/// bytes one page may assemble (`A13`, never above what one reply can carry).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadLimits {
    pub copy: CopyLimits,
    pub page_bytes: u64,
}

impl ReadLimits {
    pub const CANDIDATE: Self = Self {
        copy: CopyLimits::CANDIDATE,
        page_bytes: if ASSEMBLY_BYTES_CANDIDATE < REPLY_ITEM_BYTES {
            ASSEMBLY_BYTES_CANDIDATE
        } else {
            REPLY_ITEM_BYTES
        },
    };
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self::CANDIDATE
    }
}

pub struct PageService<Source> {
    source: Arc<Source>,
    cache: SessionCopyCache,
    meter: Arc<GatewayMeter>,
    slots: ReadSlots,
    assembly_bytes: u64,
}

/// Where an assembly starts and what it leaves in the copy.
struct AssemblyPlan {
    goal: AssemblyGoal,
    message_limit: u32,
    first_read: Option<SourcePageSelector>,
    copied_newest_first: Vec<ViewedItem>,
    known_pin: Option<(String, SessionPosition)>,
    /// For `NewestThroughHit`: the history the hit belongs to; another history's cut expires it.
    hit_history: Option<String>,
}

enum Assembly {
    Done {
        pin_id: String,
        as_of: SessionPosition,
        newest_place: Option<u64>,
        messages: AssembledMessages,
        source_exhausted: bool,
    },
    Reply(ReadPageReply),
}

impl<Source: SessionSource> PageService<Source> {
    pub fn new(source: Arc<Source>, limits: ReadLimits) -> Self {
        let meter = Arc::new(GatewayMeter::default());
        Self {
            source,
            cache: SessionCopyCache::new(limits.copy),
            slots: ReadSlots::new(meter.clone()),
            meter,
            assembly_bytes: limits.page_bytes.min(REPLY_ITEM_BYTES),
        }
    }

    pub fn cache(&self) -> &SessionCopyCache {
        &self.cache
    }

    pub fn counters(&self) -> GatewayCounters {
        let copy = self.cache.counters();
        GatewayCounters {
            page_requests_total: GatewayMeter::read(&self.meter.page_requests_total),
            source_reads_total: GatewayMeter::read(&self.meter.source_reads_total),
            source_cancels_total: GatewayMeter::read(&self.meter.source_cancels_total),
            search_requests_total: GatewayMeter::read(&self.meter.search_requests_total),
            active_slots: GatewayMeter::read(&self.meter.active_slots),
            copy_bytes_current: copy.copy_bytes_current,
            copy_bytes_peak: copy.copy_bytes_peak,
            unloaded_changes_current: copy.unloaded_changes_current,
            dirty_ranges_marked_total: copy.dirty_ranges_marked_total,
            sessions_cached: copy.sessions_cached,
        }
    }

    pub async fn read_page(
        &self,
        arguments: ReadPageArguments,
        cancellation: CancellationToken,
    ) -> Result<ReadPageReply, SourceReadError> {
        self.read_with_baseline(arguments, cancellation, None).await
    }

    pub(crate) async fn read_with_baseline(
        &self,
        arguments: ReadPageArguments,
        cancellation: CancellationToken,
        baseline: Option<SourcePage>,
    ) -> Result<ReadPageReply, SourceReadError> {
        GatewayMeter::count(&self.meter.page_requests_total);
        let _slot = self
            .slots
            .acquire(&cancellation)
            .await
            .ok_or(SourceReadError::Cancelled)?;
        let target = arguments.target.clone();
        let ticket = self.cache.begin_read(&target);
        let byte_limit = u64::from(arguments.max_bytes).min(self.assembly_bytes);
        let plan = match &arguments.selector {
            PageSelector::Newest => AssemblyPlan {
                goal: AssemblyGoal::NewestMessages,
                message_limit: arguments.message_limit,
                first_read: Some(SourcePageSelector::Newest),
                copied_newest_first: Vec::new(),
                known_pin: None,
                hit_history: None,
            },
            PageSelector::NewestThroughHit { hit } => AssemblyPlan {
                goal: AssemblyGoal::ThroughItem {
                    item_id: hit.item_id.clone(),
                },
                message_limit: arguments.message_limit,
                first_read: Some(SourcePageSelector::Newest),
                copied_newest_first: Vec::new(),
                known_pin: None,
                hit_history: Some(hit.history_id.clone()),
            },
            PageSelector::OlderThan { pin_id, before } => {
                let run = match self.cache.older_run(&ticket, pin_id, before.0) {
                    Ok(run) => run,
                    Err(reason) => return Ok(ReadPageReply::StartAgain { target, reason }),
                };
                AssemblyPlan {
                    goal: AssemblyGoal::NewestMessages,
                    message_limit: arguments.message_limit,
                    first_read: run
                        .source_before
                        .map(|place| SourcePageSelector::OlderThan {
                            pin_id: pin_id.clone(),
                            before: DecimalPosition(place),
                        }),
                    copied_newest_first: run.items_newest_first,
                    known_pin: Some((pin_id.clone(), run.as_of)),
                    hit_history: None,
                }
            }
            PageSelector::Around { hit } => {
                return self
                    .read_around(
                        &target,
                        hit.clone(),
                        arguments.message_limit,
                        byte_limit,
                        &cancellation,
                    )
                    .await;
            }
        };
        let is_older = matches!(arguments.selector, PageSelector::OlderThan { .. });
        let fresh_pin = !is_older;
        let (pin_id, as_of, newest_place, messages, source_exhausted) = match self
            .assemble(&target, &ticket, plan, byte_limit, &cancellation, baseline)
            .await?
        {
            Assembly::Done {
                pin_id,
                as_of,
                newest_place,
                messages,
                source_exhausted,
            } => (pin_id, as_of, newest_place, messages, source_exhausted),
            Assembly::Reply(reply) => return Ok(reply),
        };
        let sent_item_ids = messages
            .messages
            .iter()
            .flatten()
            .filter_map(|item| {
                ViewedItem::read(item.clone())
                    .ok()
                    .map(|viewed| viewed.view.id)
            })
            .collect();
        let older_beyond = !messages.unsent_newest_first.is_empty() || !source_exhausted;
        let completed = CompletedRead {
            pin_id: pin_id.clone(),
            as_of: as_of.clone(),
            newest_place,
            loaded_oldest_place: messages.oldest_sent_place,
            unsent_newest_first: messages.unsent_newest_first,
            source_exhausted,
            sent_item_ids,
            fresh_pin,
        };
        if self.cache.complete_read(&ticket, completed).is_err() {
            // The session copy was closed or replaced while this read ran: discard it.
            return Ok(ReadPageReply::StartAgain {
                target,
                reason: StartAgainReason::PinExpired,
            });
        }
        let edge = |more: bool, place: Option<u64>| match (more, place) {
            (true, Some(place)) => PageEdge::More {
                from: DecimalPosition(place),
            },
            _ => PageEdge::Exhausted,
        };
        let newest_sent = messages
            .messages
            .iter()
            .flatten()
            .filter_map(|item| ViewedItem::read(item.clone()).ok())
            .map(|viewed| viewed.view.order)
            .max();
        Ok(ReadPageReply::Ok {
            target,
            page: AssembledPage {
                pin_id,
                as_of,
                older: edge(older_beyond, messages.oldest_sent_place),
                newer: edge(is_older, newest_sent),
                messages: into_groups(messages.messages),
                hit: None,
                hit_depth: messages.hit_depth,
            },
        })
    }

    async fn assemble(
        &self,
        target: &SessionRef,
        ticket: &CopyTicket,
        plan: AssemblyPlan,
        byte_limit: u64,
        cancellation: &CancellationToken,
        mut baseline: Option<SourcePage>,
    ) -> Result<Assembly, SourceReadError> {
        let limits = AssemblyLimits {
            message_limit: plan.message_limit,
            byte_limit,
        };
        let mut assembler = MessageAssembler::new(limits, plan.goal);
        // The bytes this read holds beyond the copy: re-charged as each source read arrives and
        // is assembled, so items the assembler counts but does not hold are never charged.
        let mut charge: Option<InFlightCharge> = None;
        let plan_items = plan.copied_newest_first.len();
        let copied_bytes: u64 = plan
            .copied_newest_first
            .iter()
            .map(|item| item.view.byte_len as u64)
            .sum();
        for item in plan.copied_newest_first {
            push(&mut assembler, item)?;
        }
        let hit_history = plan.hit_history;
        let mut pin = plan.known_pin;
        let mut newest_place = None;
        let mut next_read = plan.first_read;
        let mut items_read = plan_items;
        let mut older_left_unread = false;
        while !assembler.is_finished() {
            let Some(selector) = next_read.take() else {
                assembler.history_exhausted();
                break;
            };
            let request = SourcePageRequest {
                target: target.clone(),
                selector,
                item_limit: SOURCE_ITEMS_PER_READ,
                max_bytes: u32::try_from(byte_limit).unwrap_or(u32::MAX),
            };
            let answer = match baseline.take() {
                Some(page) => SourcePageOutcome::Page(page),
                None => self.read_source(request, cancellation).await?,
            };
            let page = match answer {
                SourcePageOutcome::Page(page) => page,
                // An older item too large for the page, after items already read, ends the read
                // like any byte overflow: the whole messages that fit still answer.
                SourcePageOutcome::ItemTooLarge { needed_bytes } if items_read > 0 => {
                    assembler.older_item_too_large(needed_bytes);
                    older_left_unread = true;
                    break;
                }
                ending => return Ok(Assembly::Reply(source_ending(target, ending, byte_limit))),
            };
            items_read += page.items.len();
            let SourcePage {
                pin_id,
                as_of,
                items,
                older,
                ..
            } = page;
            match &pin {
                Some((held, _)) if *held != pin_id => {
                    return Err(SessionSourceError::Unavailable.into());
                }
                Some(_) => {}
                None => {
                    // A hit names its history: through another history's cut it has expired,
                    // even where an item with its id exists (`R37`; the source checks `Around`).
                    if hit_history
                        .as_deref()
                        .is_some_and(|history| history != history_of(&as_of))
                    {
                        return Ok(Assembly::Reply(ReadPageReply::HitExpired {
                            target: target.clone(),
                        }));
                    }
                    pin = Some((pin_id.clone(), as_of.clone()));
                }
            }
            if newest_place.is_none() {
                newest_place = items
                    .last()
                    .and_then(|item| ViewedItem::read(item.clone()).ok())
                    .map(|viewed| viewed.view.order);
            }
            let page_bytes: u64 = items.iter().map(|item| item.byte_len() as u64).sum();
            drop(charge.take());
            let held = assembler.held_bytes().saturating_sub(copied_bytes);
            let page_charge = self.cache.charge_in_flight(ticket, held + page_bytes);
            let as_of_event = as_of.event().0;
            for item in items.into_iter().rev() {
                let viewed = ViewedItem::read(item).map_err(|_| SessionSourceError::Unavailable)?;
                let merged = self.cache.merge_retained(ticket, as_of_event, viewed);
                push(&mut assembler, merged)?;
            }
            drop(page_charge);
            let held = assembler.held_bytes().saturating_sub(copied_bytes);
            charge = Some(self.cache.charge_in_flight(ticket, held));
            next_read = match older {
                PageEdge::More { from } => Some(SourcePageSelector::OlderThan {
                    pin_id,
                    before: from,
                }),
                PageEdge::Exhausted => None,
            };
        }
        let source_exhausted = next_read.is_none() && !older_left_unread;
        let (pin_id, as_of) = pin.ok_or(SessionSourceError::Unavailable)?;
        drop(charge);
        match assembler.finish() {
            AssemblyOutcome::Assembled(messages) => Ok(Assembly::Done {
                pin_id,
                as_of,
                newest_place,
                // Items read past the held run were let go: the source holds the rest.
                source_exhausted: source_exhausted && !messages.unsent_cut_short,
                messages,
            }),
            AssemblyOutcome::MessageTooLarge { needed_bytes } => {
                Ok(Assembly::Reply(too_large(target, needed_bytes, byte_limit)))
            }
            AssemblyOutcome::HitTooDeep => Ok(Assembly::Reply(ReadPageReply::HitTooDeep {
                target: target.clone(),
                limit: limits.message_limit,
            })),
            AssemblyOutcome::HitMissing => Ok(Assembly::Reply(ReadPageReply::HitExpired {
                target: target.clone(),
            })),
        }
    }

    async fn read_around(
        &self,
        target: &SessionRef,
        hit: agentstudio_gateway_contract::session_read_wire::SearchHitRef,
        message_limit: u32,
        byte_limit: u64,
        cancellation: &CancellationToken,
    ) -> Result<ReadPageReply, SourceReadError> {
        let hit_item_id = hit.item_id.clone();
        let request = SourcePageRequest {
            target: target.clone(),
            selector: SourcePageSelector::Around { hit },
            item_limit: SOURCE_ITEMS_PER_READ,
            max_bytes: u32::try_from(byte_limit).unwrap_or(u32::MAX),
        };
        let page = match self.read_source(request, cancellation).await? {
            SourcePageOutcome::Page(page) => page,
            ending => return Ok(source_ending(target, ending, byte_limit)),
        };
        let window = page
            .items
            .into_iter()
            .map(|item| ViewedItem::read(item).map_err(|_| SessionSourceError::Unavailable))
            .collect::<Result<Vec<_>, _>>()?;
        let limits = AssemblyLimits {
            message_limit,
            byte_limit,
        };
        let around = match assemble_around(window, &hit_item_id, limits)
            .map_err(|_| SessionSourceError::Unavailable)?
        {
            AroundOutcome::Assembled(around) => around,
            AroundOutcome::HitTooLarge { needed_bytes } => {
                return Ok(too_large(target, needed_bytes, byte_limit));
            }
            AroundOutcome::HitMissing => {
                return Ok(ReadPageReply::HitExpired {
                    target: target.clone(),
                });
            }
        };
        let places: Vec<u64> = around
            .messages
            .iter()
            .flatten()
            .filter_map(|item| ViewedItem::read(item.clone()).ok())
            .map(|viewed| viewed.view.order)
            .collect();
        // Past an edge lies more when the bounds left window messages out or the source has more.
        let edge = |more: bool, place: Option<u64>| match (more, place) {
            (true, Some(place)) => PageEdge::More {
                from: DecimalPosition(place),
            },
            _ => PageEdge::Exhausted,
        };
        let older_more = around.older_left_out || matches!(page.older, PageEdge::More { .. });
        let newer_more = around.newer_left_out || matches!(page.newer, PageEdge::More { .. });
        Ok(ReadPageReply::Ok {
            target: target.clone(),
            page: AssembledPage {
                pin_id: page.pin_id,
                as_of: page.as_of,
                messages: into_groups(around.messages),
                older: edge(older_more, places.iter().min().copied()),
                newer: edge(newer_more, places.iter().max().copied()),
                hit: page.hit,
                hit_depth: None,
            },
        })
    }

    pub async fn search(
        &self,
        arguments: SearchArguments,
        scope: &GatewayScope,
        cancellation: CancellationToken,
    ) -> Result<SearchReply, SourceReadError> {
        GatewayMeter::count(&self.meter.search_requests_total);
        let _slot = self
            .slots
            .acquire(&cancellation)
            .await
            .ok_or(SourceReadError::Cancelled)?;
        let SearchScope::Workspace { endpoint } = arguments.scope;
        let guard = SourceReadGuard::start(self.meter.clone(), &cancellation);
        let token = guard.token();
        let request = SourceSearchRequest {
            endpoint,
            words: arguments.words,
            limit: arguments.limit,
        };
        let result = tokio::select! {
            () = cancellation.cancelled() => return Err(SourceReadError::Cancelled),
            result = self.source.search(request, token) => result,
        };
        if !matches!(result, Err(SourceReadError::Cancelled)) {
            guard.answered();
        }
        let result = result?;
        // Hits outside this gateway's scope stay out.
        let hits = result
            .hits
            .into_iter()
            .filter(|hit| scope.allows(&hit.target))
            .collect();
        Ok(SearchReply::Ok {
            hits,
            truncated: result.truncated,
        })
    }

    async fn read_source(
        &self,
        request: SourcePageRequest,
        cancellation: &CancellationToken,
    ) -> Result<SourcePageOutcome, SourceReadError> {
        let guard = SourceReadGuard::start(self.meter.clone(), cancellation);
        let token = guard.token();
        let outcome = tokio::select! {
            () = cancellation.cancelled() => return Err(SourceReadError::Cancelled),
            outcome = self.source.read_page(request, token) => outcome,
        };
        if !matches!(outcome, Err(SourceReadError::Cancelled)) {
            guard.answered();
        }
        outcome
    }
}

/// The history a position lies in: a saved history, or one in-memory Router run.
fn history_of(position: &SessionPosition) -> &str {
    match position {
        SessionPosition::SavedHistory { history_id, .. } => history_id,
        SessionPosition::InMemoryRun { router_run_id, .. } => router_run_id,
    }
}

fn too_large(target: &SessionRef, needed_bytes: u64, limit_bytes: u64) -> ReadPageReply {
    ReadPageReply::MessageTooLarge {
        target: target.clone(),
        needed_bytes: u32::try_from(needed_bytes).unwrap_or(u32::MAX),
        limit_bytes: u32::try_from(limit_bytes).unwrap_or(u32::MAX),
    }
}

/// The reply for a source read that ended without a page.
fn source_ending(target: &SessionRef, ending: SourcePageOutcome, byte_limit: u64) -> ReadPageReply {
    match ending {
        SourcePageOutcome::ItemTooLarge { needed_bytes } => {
            too_large(target, needed_bytes, byte_limit)
        }
        SourcePageOutcome::HitExpired | SourcePageOutcome::Page(_) => ReadPageReply::HitExpired {
            target: target.clone(),
        },
        SourcePageOutcome::StartAgain(reason) => ReadPageReply::StartAgain {
            target: target.clone(),
            reason,
        },
    }
}

/// Push one item; a source that breaks descending place order is unavailable, not trusted.
fn push(assembler: &mut MessageAssembler, item: ViewedItem) -> Result<(), SourceReadError> {
    assembler
        .push_older(item)
        .map(|_| ())
        .map_err(|_| SessionSourceError::Unavailable.into())
}

fn into_groups(messages: Vec<Vec<RawRouterItem>>) -> Vec<MessageGroup> {
    messages
        .into_iter()
        .map(|items| MessageGroup { items })
        .collect()
}

#[cfg(test)]
#[path = "page_service_test.rs"]
mod tests;

#[cfg(test)]
#[path = "page_service_bounds_test.rs"]
mod bounds_tests;
