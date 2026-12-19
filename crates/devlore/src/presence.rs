//! Presence (issue #15; ADR 0028): telling a human's Orca board what
//! devlore just did. A stage change moves the issue's card to the stage's
//! column (`orca.columns.<stage>`); a spec hand-off opens the issue's tab
//! and marks the card unread; `awaiting-merge` opens the PR's tab and marks
//! the card unread.
//!
//! Presence is **fire-and-forget**: a call that fails is written to the
//! presence log (`<paths.cache>/presence.log`) and remembered for `devlore
//! doctor` (`<paths.cache>/presence-failure.txt`, cleared by a later event
//! whose calls all work), and a warning goes to stderr, but the command
//! that triggered it never fails because of it. After a call that Orca
//! doesn't answer in time, the command makes no more presence calls.
//!
//! The library's commands don't know which backend is configured: they call
//! [`notify`], which reaches the [`Hook`] that the binary set for the
//! current thread ([`with_hook`]), or does nothing. So a library caller (a
//! test, the milestone runner's threads) gets no presence unless it asks.

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;

use devlore_core::build::stage::Stage;
use devlore_core::config::Config;
use devlore_core::config::model::Presence as PresenceKind;
use devlore_core::run::{ORCA, pick_presence};
use devlore_launch::orca::{self, NoPresence, OrcaCli, OrcaPresence, Presence};
use devlore_launch::process::now;

/// Something presence shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Issue `issue` moved from stage `from` (`None`: unknown) to `to`.
    /// `pr_url` is its PR's web link, when it has one.
    Stage {
        issue: u64,
        from: Option<Stage>,
        to: Stage,
        pr_url: Option<String>,
    },
    /// Spec `issue` was handed to the human.
    Handoff { issue: u64, issue_url: String },
}

/// Where events go.
pub trait Hook {
    fn event(&self, event: &Event);
}

thread_local! {
    static HOOK: RefCell<Option<Rc<dyn Hook>>> = const { RefCell::new(None) };
}

/// Runs `f` with `hook` receiving this thread's events.
pub fn with_hook<R>(hook: Rc<dyn Hook>, f: impl FnOnce() -> R) -> R {
    let previous = HOOK.with(|h| h.replace(Some(hook)));
    let out = f();
    HOOK.with(|h| *h.borrow_mut() = previous);
    out
}

/// Sends `event` to this thread's hook, if any.
pub fn notify(event: Event) {
    let hook = HOOK.with(|h| h.borrow().clone());
    if let Some(hook) = hook {
        hook.event(&event);
    }
}

/// The presence log, `<cache>/presence.log`.
pub fn log_path(cache: &std::path::Path) -> PathBuf {
    cache.join("presence.log")
}

/// The last failure, `<cache>/presence-failure.txt`, for `doctor`.
pub fn failure_path(cache: &std::path::Path) -> PathBuf {
    cache.join("presence-failure.txt")
}

/// The last presence failure recorded in `cache`, for `doctor`.
pub fn last_failure(cache: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(failure_path(cache))
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// The hook the binary sets: picks the backend the first time an event
/// comes (so a command that changes nothing never asks Orca anything), and
/// logs failures.
pub struct Notifier {
    config: Config,
    /// The `orca` CLI on `PATH`, if any.
    orca: Option<PathBuf>,
    /// devlore's cache directory, for the log; `None`: no log.
    cache: Option<PathBuf>,
    backend: RefCell<Option<Box<dyn Presence>>>,
    /// Warnings for stderr.
    warnings: RefCell<Vec<String>>,
    /// A call got no answer: make no more in this command.
    gave_up: Cell<bool>,
    action_timeout: std::time::Duration,
    /// A call failed in this command (so an earlier failure isn't cleared).
    had_failure: Cell<bool>,
}

impl Notifier {
    pub fn new(config: &Config, orca: Option<PathBuf>, cache: Option<PathBuf>) -> Self {
        Notifier {
            config: config.clone(),
            orca,
            cache,
            backend: RefCell::new(None),
            warnings: RefCell::new(Vec::new()),
            gave_up: Cell::new(false),
            had_failure: Cell::new(false),
            action_timeout: orca::ACTION_TIMEOUT,
        }
    }

    /// Gives Orca `timeout` for each action instead of
    /// [`orca::ACTION_TIMEOUT`] (tests).
    pub fn with_action_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.action_timeout = timeout;
        self
    }

    /// The warnings so far (one line each), emptied.
    pub fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut self.warnings.borrow_mut())
    }

    fn backend(&self) -> Box<dyn Presence> {
        if self.config.presence == Some(PresenceKind::None) {
            return Box::new(NoPresence);
        }
        let state = orca::probe(self.orca.as_deref());
        let picked = pick_presence(self.config.presence, state);
        match (&self.orca, picked.name == ORCA && !picked.unusable) {
            (Some(program), true) => {
                let o = self.config.orca.as_ref();
                let mut cli = OrcaCli::new(program);
                cli.action_timeout = self.action_timeout;
                Box::new(OrcaPresence {
                    cli,
                    repo: o.and_then(|o| o.repo.clone()),
                    columns: o.and_then(|o| o.columns.clone()).unwrap_or_default(),
                })
            }
            _ => {
                if picked.unusable {
                    self.failed(&format!("presence: {}", picked.reason));
                }
                Box::new(NoPresence)
            }
        }
    }

    fn failed(&self, why: &str) {
        self.had_failure.set(true);
        let at = now().rfc3339;
        if let Some(cache) = &self.cache {
            let _ = std::fs::create_dir_all(cache);
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_path(cache))
            {
                let _ = writeln!(f, "{at} presence failed: {why}");
            }
            let _ = std::fs::write(failure_path(cache), format!("{at}: {why}\n"));
        }
        self.warnings.borrow_mut().push(format!(
            "warning: presence (orca): {why}; carrying on (see `devlore doctor`)"
        ));
    }

    /// Makes `calls` in order. Once a call gets no answer in its time, no
    /// more presence calls are made in this command, so presence never
    /// adds more than one timeout to a command. When every call of the
    /// event worked, an earlier failure `doctor` would show is cleared.
    fn run(&self, calls: Vec<Call<'_>>) {
        if self.gave_up.get() {
            return;
        }
        if self.backend.borrow().is_none() {
            let b = self.backend();
            *self.backend.borrow_mut() = Some(b);
        }
        let mut all_ok = true;
        for call in calls {
            if self.gave_up.get() {
                return;
            }
            let result = {
                let backend = self.backend.borrow();
                call(backend.as_deref().expect("set above"))
            };
            if let Err(why) = result {
                all_ok = false;
                if why.contains(orca::NO_ANSWER) {
                    self.gave_up.set(true);
                    self.failed(&format!("{why}; no more presence calls in this command"));
                } else {
                    self.failed(&why);
                }
            }
        }
        if all_ok
            && !self.had_failure.get()
            && let Some(cache) = &self.cache
        {
            let _ = std::fs::remove_file(failure_path(cache));
        }
    }
}

/// One presence call of an event.
type Call<'a> = Box<dyn Fn(&dyn Presence) -> Result<(), String> + 'a>;

impl Hook for Notifier {
    fn event(&self, event: &Event) {
        match event {
            Event::Stage {
                issue,
                from,
                to,
                pr_url,
            } => {
                if *from == Some(*to) {
                    return;
                }
                let mut calls: Vec<Call<'_>> = vec![Box::new(|p| p.stage(*issue, to.as_str()))];
                if *to == Stage::AwaitingMerge {
                    if let Some(url) = pr_url {
                        calls.push(Box::new(move |p| p.open_tab(url)));
                    }
                    calls.push(Box::new(|p| p.unread(*issue)));
                }
                self.run(calls);
            }
            Event::Handoff { issue, issue_url } => self.run(vec![
                Box::new(|p| p.stage(*issue, Stage::Spec.as_str())),
                Box::new(|p| p.open_tab(issue_url)),
                Box::new(|p| p.unread(*issue)),
            ]),
        }
    }
}
