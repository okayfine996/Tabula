use std::{
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use tracing::info;

static STARTED_AT: OnceLock<Option<Instant>> = OnceLock::new();
static REPORTED: AtomicBool = AtomicBool::new(false);

pub fn begin() {
    STARTED_AT.get_or_init(|| std::env::var_os("TABULA_STARTUP_TRACE").map(|_| Instant::now()));
}

pub fn render_tree_ready() {
    let Some(Some(started_at)) = STARTED_AT.get() else {
        return;
    };
    if !REPORTED.swap(true, Ordering::Relaxed) {
        info!(
            "TABULA_STARTUP_RENDER_TREE_READY_MS={:.1}",
            started_at.elapsed().as_secs_f64() * 1000.0
        );
    }
}
