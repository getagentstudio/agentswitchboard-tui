//! Workspace labels decorate existing grants. The directory never grants access.
use super::{CentralEndpointTarget, CentralPersonLinkClient, PersonLinkError};
use agentstudio_link_core::LinkInstant;
use central_link_protocol::{
    CentralLinkRpc,
    person_link_rpc::{
        ListOrganizationWorkspaces, ListOrganizationWorkspacesRpc, OrganizationWorkspacePage,
        PERSON_WORKSPACE_PAGE_LIMIT, PersonWorkspacePageLimit,
    },
};
use fleet_rpc::Envelope;
use std::collections::{BTreeMap, BTreeSet};
use workspace_ids::WorkspaceId;

const MAX_WORKSPACE_PAGES: usize = 10;

impl<T: CentralEndpointTarget> CentralPersonLinkClient<T> {
    pub async fn list_organization_workspaces_after(
        &self,
        after: Option<WorkspaceId>,
    ) -> Result<OrganizationWorkspacePage, PersonLinkError> {
        let operation_id = String::from(self.fresh_correlation_id())
            .parse()
            .map_err(|_| PersonLinkError::RequestRefused)?;
        let limit = PersonWorkspacePageLimit::try_from(PERSON_WORKSPACE_PAGE_LIMIT)
            .map_err(|_| PersonLinkError::RequestRefused)?;
        let request = ListOrganizationWorkspacesRpc::request(Envelope {
            target: self.organization().clone(),
            body: ListOrganizationWorkspaces {
                operation_id,
                after,
                limit,
            },
        });
        ListOrganizationWorkspacesRpc::take_reply(self.call(request).await?)
            .map(|reply| reply.body)
            .ok_or(PersonLinkError::MalformedReply)
    }

    pub(in crate::remote) async fn granted_workspace_names(
        &self,
        grants: &BTreeSet<(String, String)>,
        deadline: LinkInstant,
    ) -> BTreeMap<String, Option<String>> {
        let wanted: BTreeSet<_> = grants.iter().map(|(_, id)| id.as_str()).collect();
        let mut names = {
            let cache = self
                .workspace_names
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            wanted
                .iter()
                .filter_map(|&id| cache.get(id).map(|name| (id.to_owned(), name.clone())))
                .collect::<BTreeMap<_, _>>()
        };
        if names.len() == wanted.len() {
            return names;
        }
        let mut after = None;
        for _ in 0..MAX_WORKSPACE_PAGES {
            let page = tokio::select! {
                biased;
                () = self.clock.sleep_until(deadline) => break,
                result = self.list_organization_workspaces_after(after.clone()) => result,
            };
            let Ok(page) = page else { break };
            for entry in page.workspaces {
                let id = entry.workspace.workspace_id.to_string();
                if wanted.contains(id.as_str()) {
                    names.insert(id, Some(entry.workspace.name.as_str().to_owned()));
                }
            }
            // A timeout, invalid cursor or page cap leaves unknown IDs retryable.
            if page.next.is_none() {
                for id in &wanted {
                    names.entry((*id).to_owned()).or_insert(None);
                }
                break;
            }
            if names.len() == wanted.len() || page.next <= after {
                break;
            }
            after = page.next;
        }
        // Keep only names needed by this refresh, including any completed pages.
        self.workspace_names
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone_from(&names);
        names
    }
}
