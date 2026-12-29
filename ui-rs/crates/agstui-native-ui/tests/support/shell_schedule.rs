//! Run the real shell with one async worker. Vary task handoffs without waiting for wall time.
//! Each nextest process has its own schedule. Set SHELL_SCHEDULE_SEED to replay its draws.
use std::{
    cell::Cell,
    sync::atomic::{AtomicU64, Ordering},
};
static RUN: AtomicU64 = AtomicU64::new(1);
use tokio::runtime::Runtime;

thread_local! {
    static DRAW:Cell<u64>=Cell::new(RUN.load(Ordering::Relaxed));
}
fn seed() -> u64 {
    let replay = std::env::var("SHELL_SCHEDULE_SEED")
        .ok()
        .map(|s| s.parse::<u64>().unwrap());
    replay.unwrap_or_else(|| {
        let repeat = u64::from(std::process::id());
        std::thread::current()
            .name()
            .unwrap_or("shell")
            .bytes()
            .fold(1u64, |n, c| n.wrapping_mul(31).wrapping_add(u64::from(c)))
            .wrapping_add(repeat)
    })
}
pub fn turns() -> usize {
    DRAW.with(|state| {
        let sample = state
            .get()
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1);
        state.set(sample);
        (sample >> 61) as usize
    })
}
pub fn handoff() {
    for _ in 0..turns() {
        std::thread::yield_now();
    }
}

// Allow the relay to run while layout or keyboard handling owns the UI thread.
pub fn default_app() -> opentui::app::App {
    let app = opentui::app::App::headless(Default::default()).unwrap();
    schedule_ui(&app);
    app
}
pub fn schedule_ui(app: &opentui::app::App) {
    app.on_key_capture(|_, _| handoff());
    app.on_headless_frame(|cx, _| {
        handoff();
        cx.app().defer(|_| handoff());
    });
    app.on_layout_changed(|_, _, _| {
        let steps = 1usize << (turns() + 1);
        for _ in 0..steps {
            handoff();
        }
    });
}

pub struct ShellSchedule {
    pub runtime: Runtime,
    #[cfg(target_os = "linux")]
    previous: rustix::thread::CpuSet,
}
impl ShellSchedule {
    pub fn new() -> Self {
        let seed = seed();
        let workers = if std::env::var("SHELL_SCHEDULE_WORKERS").as_deref() == Ok("2") {
            2
        } else {
            1
        };
        eprintln!("shell seed={seed}, workers={workers}");
        RUN.store(seed, Ordering::Relaxed);
        DRAW.set(seed);
        // Child threads inherit the calling test thread's affinity. Spread
        // independent nextest processes over the runner's permitted CPUs.
        #[cfg(target_os = "linux")]
        let previous = {
            use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
            let allowed = sched_getaffinity(None).unwrap();
            let index = usize::try_from(seed % u64::from(allowed.count())).unwrap();
            let cpu = (0..CpuSet::MAX_CPU)
                .filter(|&n| allowed.is_set(n))
                .nth(index)
                .unwrap();
            let mut selected = CpuSet::new();
            selected.set(cpu);
            sched_setaffinity(None, &selected).unwrap();
            assert_eq!(sched_getaffinity(None).unwrap().count(), 1);
            allowed
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .max_blocking_threads(2)
            .global_queue_interval(u32::try_from(turns() + 1).unwrap())
            .event_interval(u32::try_from(turns() + 1).unwrap())
            .on_thread_start(move || DRAW.set(seed.rotate_left(17)))
            .on_thread_park(handoff)
            .enable_all()
            .build()
            .unwrap();
        Self {
            runtime,
            #[cfg(target_os = "linux")]
            previous,
        }
    }
}
#[cfg(target_os = "linux")]
impl Drop for ShellSchedule {
    fn drop(&mut self) {
        rustix::thread::sched_setaffinity(None, &self.previous).unwrap();
    }
}
macro_rules! one_worker {
    () => {
        let schedule = $crate::shell_schedule::ShellSchedule::new();
        let _entered = schedule.runtime.enter();
    };
}
pub(crate) use one_worker;

/// Dispatch both mouse edges at the painted word, with no key shortcut fallback.
pub fn tap_word(app: &opentui::app::App, word: &str) {
    use opentui::input::{Event, Modifiers, MouseButton, MouseEvent, MouseEventKind};
    let frame = app.last_frame().expect("tap requires a painted frame");
    let (x, y) = (0..frame.height)
        .map(|index| {
            if word == "Reload live tail" {
                index
            } else {
                frame.height - 1 - index
            }
        })
        .find_map(|y| {
            let row = frame.row(y);
            let start = row.find(word)?;
            Some((
                u16::try_from(row.get(..start)?.chars().count()).unwrap() + 1,
                y,
            ))
        })
        .unwrap_or_else(|| panic!("missing {word}: {}", frame.text()));
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.dispatch(Event::Mouse(MouseEvent {
            kind,
            x,
            y: u16::try_from(y).unwrap(),
            modifiers: Modifiers::NONE,
        }));
    }
}
