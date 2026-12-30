//! Live numbers and the much slower transcript scan have separate queues. A
//! dashboard can show stats, change windows and open Recommend during a scan.
use std::sync::mpsc::{self, Receiver, Sender};

use super::{AuditSummary, ContextSnapshot, StatsSnapshot, WINDOWS};
use crate::{audit, context_audit, telemetry};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Refresh {
    Tick,
    Tab,
    Applied,
    Resume,
    Window,
    Full,
}

impl Refresh {
    fn check_audit(self, tab: usize) -> bool {
        self >= Self::Resume || self == Self::Tab && matches!(tab, 0 | 2)
    }

    fn check_context(self, tab: usize) -> bool {
        matches!(self, Self::Full | Self::Resume) || self == Self::Tab && tab == 4
    }
}

struct Request {
    id: u64,
    window: usize,
    tab: usize,
    refresh: Refresh,
}

pub(super) struct Update {
    pub window: usize,
    pub stats: Option<StatsSnapshot>,
    pub context: Option<ContextSnapshot>,
    pub recommended: bool,
    id: u64,
}

pub(super) struct Workers {
    stats: Sender<Request>,
    audit: Sender<(usize, bool)>,
    updates: Receiver<Update>,
    pub summaries: Receiver<(usize, AuditSummary)>,
    requested: u64,
    finished: u64,
}

impl Workers {
    pub fn start() -> Self {
        let (stats, requests) = mpsc::channel();
        let (audit, checks) = mpsc::channel();
        let (send, updates) = mpsc::channel();
        let (publish, summaries) = mpsc::channel();
        std::thread::spawn(move || stats_worker(requests, send));
        std::thread::spawn(move || audit_worker(checks, publish));
        Self {
            stats,
            audit,
            updates,
            summaries,
            requested: 0,
            finished: 0,
        }
    }

    pub fn request(&mut self, window: usize, tab: usize, refresh: Refresh) {
        self.requested += 1;
        let _ = self.stats.send(Request {
            id: self.requested,
            window,
            tab,
            refresh,
        });
        if refresh.check_audit(tab) {
            let _ = self.audit.send((window, refresh >= Refresh::Window));
        }
    }

    pub fn pending(&self) -> bool {
        self.requested != self.finished
    }

    pub fn update(&mut self) -> Option<Update> {
        let update = self.updates.try_recv().ok()?;
        self.finished = update.id;
        Some(update)
    }
}

fn audit_worker(checks: Receiver<(usize, bool)>, publish: Sender<(usize, AuditSummary)>) {
    let mut cache = audit::AuditCache::default();
    let mut inputs = Vec::new();
    while let Ok((mut window, mut force)) = checks.recv() {
        for (next, manual) in checks.try_iter() {
            window = next;
            force |= manual;
        }
        // New telemetry can identify a hook rewrite even with unchanged transcripts.
        let latest = telemetry::dashboard_inputs();
        let cutoff = WINDOWS[window]
            .1
            .map(|d| telemetry::now_secs().saturating_sub(d));
        let result = audit::refresh_summary(cutoff, &mut cache, force || latest != inputs);
        inputs = latest;
        if let Some(summary) = result
            && publish.send((window, summary)).is_err()
        {
            break;
        }
    }
}

fn stats_worker(requests: Receiver<Request>, results: Sender<Update>) {
    let mut models = telemetry::ModelTimelineCache::default();
    let mut inputs = Vec::new();
    let mut expires = 0;
    let mut last_stats = 0;
    let mut recommendations_current = false;
    while let Ok(mut req) = requests.recv() {
        for mut next in requests.try_iter() {
            next.refresh = req.refresh.max(next.refresh);
            req = next;
        }
        let Request {
            id,
            window,
            tab,
            refresh,
        } = req;
        let now = telemetry::now_secs();
        let latest = telemetry::dashboard_inputs();
        let changed = latest != inputs || now < last_stats || now >= expires;
        inputs = latest;
        // A live update should neither generate a report nor move the action
        // under the user's cursor. Revisit it on activation or explicit refresh.
        let recommended = tab == 5 && refresh != Refresh::Tick;
        let reload = changed
            || refresh >= Refresh::Window
            || refresh == Refresh::Applied
            || recommended && !recommendations_current;
        let stats = reload.then(|| {
            let (stats, until) =
                telemetry::load_snapshot_with_cache(WINDOWS[window].1, &mut models, recommended);
            expires = until;
            last_stats = now;
            recommendations_current = recommended;
            stats
        });
        let context = refresh
            .check_context(tab)
            .then(context_audit::load_snapshot);
        if results
            .send(Update {
                id,
                window,
                stats,
                context,
                recommended,
            })
            .is_err()
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_activation_or_user_actions_request_session_and_context_scans() {
        for tab in 0..super::super::NUM_TABS {
            assert!(!Refresh::Tick.check_audit(tab));
            assert!(!Refresh::Tick.check_context(tab));
            assert_eq!(Refresh::Tab.check_audit(tab), matches!(tab, 0 | 2));
            assert_eq!(Refresh::Tab.check_context(tab), tab == 4);
            for event in [Refresh::Resume, Refresh::Full] {
                assert!(event.check_audit(tab));
                assert!(event.check_context(tab));
            }
            assert!(Refresh::Window.check_audit(tab));
        }
    }
}
