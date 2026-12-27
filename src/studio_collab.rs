//! Live collaboration of an open Studio: reloads a file that another program changed, and lets an
//! agent of the same user read the selection and move the cursor over the loopback bridge.
//! [`LiveStudio`] outlives the `F6` switch between the canvas and the text editor.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use bitefoundry_docx::{DocTarget, DocxDocument, DocxError};
use bitefoundry_runtime::{
    live_watch::{ExternalChangeTracker, LiveWatcher},
    watch::FileStamp,
};
use bitefoundry_serve::studio_bridge::{
    GotoRequest, SelectionSnapshot, SharedSelection, StudioBridge,
};
use crossterm::event::{Event, MouseEventKind};
use serde_json::{json, Value};

pub(crate) const APP: &str = "docx";

/// The longest an idle event loop waits for input before it looks at timers.
pub(crate) const IDLE_POLL_MS: u64 = 50;

/// How often that wait looks for the file watcher and agents, which cannot interrupt it.
const WAKE_POLL: Duration = Duration::from_millis(5);

/// The bytes of the open file as last read or written; tracks nothing for an unsaved document.
#[derive(Debug, Clone, Default)]
pub struct DiskTracker {
    tracker: Option<ExternalChangeTracker>,
    /// Open or Save As was used since [`LiveStudio`] last looked, on the same file or another.
    pub(crate) reopened: bool,
    /// Save As was asked for the open file itself, which counts as opening it again only once
    /// the file is written: a question may come first.
    pub(crate) saving_as: bool,
}

/// Always equal: view states are compared by what they show, not by the file behind them.
impl PartialEq for DiskTracker {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for DiskTracker {}

impl DiskTracker {
    pub(crate) fn new(path: Option<&Path>, bytes: &[u8]) -> Self {
        let mut disk = Self::default();
        disk.track(path, bytes);
        disk
    }

    /// Continues from `bytes`, just read from or written to `path`.
    pub(crate) fn track(&mut self, path: Option<&Path>, bytes: &[u8]) {
        self.reopened |= std::mem::take(&mut self.saving_as);
        self.tracker = path.map(|path| ExternalChangeTracker::new(path, bytes));
    }

    /// Nothing tracked yet, for a document about to be read again in the same session.
    pub(crate) fn emptied(&self) -> Self {
        Self {
            tracker: None,
            reopened: self.reopened,
            saving_as: false,
        }
    }

    /// The tracker carried over `F6`, or one for `doc` as just opened from `path`. Unsaved
    /// edits without a tracker leave only the file stamp to go by.
    pub(crate) fn carried(
        from: Option<&Self>,
        path: Option<&Path>,
        doc: &DocxDocument,
        dirty: bool,
    ) -> Self {
        match from {
            Some(disk) if disk.tracker.is_some() => disk.clone(),
            _ => {
                let mut disk = from.cloned().unwrap_or_default();
                disk.track(path.filter(|_| !dirty), doc.source_bytes());
                disk
            }
        }
    }

    /// Whether the file now holds a version of another program that was not dismissed; `None`
    /// when it was not looked at: `stamp` still fits and `forced` is off, or it is missing.
    pub(crate) fn check(
        &mut self,
        path: Option<&Path>,
        stamp: &mut Option<FileStamp>,
        forced: bool,
    ) -> Option<bool> {
        let now = Some(path.and_then(FileStamp::capture)?);
        let moved = now != *stamp;
        *stamp = now;
        match &mut self.tracker {
            Some(tracker) => (moved || forced).then(|| tracker.has_external_change()),
            None => moved.then_some(true),
        }
    }

    pub(crate) fn keep_my_edits(&mut self) {
        if let Some(tracker) = &mut self.tracker {
            tracker.keep_my_edits();
        }
    }

    pub(crate) fn save_conflicts(&self) -> bool {
        self.tracker.as_ref().is_some_and(|t| t.save_conflicts())
    }
}

pub(crate) const KEPT: &str = "Keeping your edits; saving asks before it overwrites the file";

/// The question before a reload drops unsaved edits; `external` when the file has changed.
pub(crate) fn reload_question(external: bool) -> &'static str {
    if external {
        " File changed on disk, unsaved edits here — press y to reload from disk or [R] Reload, [K] Keep my edits"
    } else {
        " Unsaved edits — press y to reload from disk, any other key to keep"
    }
}

/// Path of the paragraph at `target`, which may name it by its `paraId`, or of the first one
/// inside it.
pub(crate) fn resolve_target(doc: &DocxDocument, target: &str) -> Result<String, &'static str> {
    let target = &doc.resolve_para_id(target).map_err(|err| match err {
        DocxError::TargetNotFound(_) => "not_found",
        _ => "invalid_target",
    })?;
    DocTarget::parse(target).map_err(|_| "invalid_target")?;
    let inside = format!("{target}/");
    let mut paras = Vec::new();
    crate::tui::paragraphs(doc.blocks(), &mut paras);
    let mut paths = paras.into_iter().map(|p| &p.path);
    let found = paths.find(|path| *path == target || path.starts_with(&inside));
    found.cloned().ok_or("not_found")
}

/// What [`LiveStudio`] needs from the canvas and the text editor.
pub trait Studio {
    fn file(&self) -> Option<&Path>;
    fn unsaved(&self) -> bool;
    /// Why the document cannot be replaced or navigated now: `editing_story`, `dirty` or
    /// `active_interaction`.
    fn busy(&self) -> Option<&'static str>;
    fn selection(&self) -> Value;
    /// Compares the file with the bytes last read or written; `true` when there is news.
    fn check_file(&mut self) -> bool;
    fn changed_on_disk(&self) -> bool;
    fn disk(&mut self) -> &mut DiskTracker;
    /// `false` leaves the document as it is and says why in the status.
    fn reload_file(&mut self) -> bool;
    /// Moves the cursor to `target`, on screen, and returns the path it is on. When it cannot,
    /// the cursor, the selection and the view stay as they are.
    fn go_to(&mut self, target: &str) -> Result<String, &'static str>;
    fn say(&mut self, status: String);
    /// Called when a [`LiveStudio::tick`] changed something on screen.
    fn refresh(&mut self) {}
    /// Called on every tick to catch up with what an action under way held back; `true` when
    /// the screen changed.
    fn settle(&mut self) -> bool {
        false
    }
}

enum Wake {
    File,
    Goto(GotoRequest),
}

/// The file watcher and the agent bridge of the document that is open.
pub struct LiveStudio {
    with_bridge: bool,
    path: Option<PathBuf>,
    watcher: Option<LiveWatcher>,
    bridge: Option<StudioBridge>,
    shared: SharedSelection,
    wake: Sender<Wake>,
    woken: Receiver<Wake>,
    /// What ended a [`Self::wait`], for the next tick.
    early: Vec<Wake>,
    check: bool,
    /// This version of the file did not open; the next change or `goto` tries again.
    reload_failed: bool,
    /// The selection may differ from the published one.
    stale: bool,
}

impl LiveStudio {
    pub fn new(with_bridge: bool) -> Self {
        let (wake, woken) = mpsc::channel();
        Self {
            with_bridge,
            path: None,
            watcher: None,
            bridge: None,
            shared: SharedSelection::default(),
            wake,
            woken,
            early: Vec::new(),
            check: false,
            reload_failed: false,
            stale: false,
        }
    }

    /// Call when the canvas or the text editor takes over the document.
    pub fn enter(&mut self) {
        (self.check, self.stale) = (true, true);
    }

    /// Call for every terminal event before it is handled.
    pub fn observe(&mut self, event: &Event) {
        self.stale |= !matches!(event, Event::Mouse(m) if m.kind == MouseEventKind::Moved);
        if let (Event::FocusGained, Some(bridge)) = (event, &self.bridge) {
            bridge.mark_active();
        }
    }

    /// Waits up to `timeout` for terminal input with `input`, which waits as long as it is told
    /// and says whether there is some. `false` comes early when the file changed or an agent
    /// called; the next [`Self::tick`] sees to that.
    pub fn wait(
        &mut self,
        timeout: Duration,
        mut input: impl FnMut(Duration) -> io::Result<bool>,
    ) -> io::Result<bool> {
        let started = Instant::now();
        let watching = self.watcher.is_some() || self.bridge.is_some();
        let step = if watching { WAKE_POLL } else { timeout };
        loop {
            if input(step.min(timeout.saturating_sub(started.elapsed())))? {
                return Ok(true);
            }
            self.early.extend(self.woken.try_iter());
            if !self.early.is_empty() || started.elapsed() >= timeout {
                return Ok(false);
            }
        }
    }

    /// Follows the document, reloads it and answers agents; `true` when the screen changed. Call
    /// it only when no terminal input is waiting, so that keys reach what they were typed for.
    pub fn tick(&mut self, app: &mut impl Studio) -> bool {
        let reopened = std::mem::take(&mut app.disk().reopened);
        let moved = reopened || app.file() != self.path.as_deref();
        let mut redraw = moved && self.follow(app);
        let mut requests = Vec::new();
        for wake in self.early.drain(..).chain(self.woken.try_iter()) {
            match wake {
                Wake::File => self.check = true,
                Wake::Goto(request) => requests.push(request),
            }
        }
        redraw |= self.sync(app);
        redraw |= app.settle();
        if redraw {
            app.refresh();
            self.stale = true;
        }
        for request in requests {
            redraw |= self.goto(app, request);
        }
        if self.stale {
            self.publish(app);
        }
        redraw
    }

    /// Shows agents the selection as it is now.
    fn publish(&mut self, app: &impl Studio) {
        self.stale = false;
        if self.bridge.is_some() {
            *self.shared.write().unwrap_or_else(PoisonError::into_inner) = snapshot(app);
        }
    }

    /// Moves the watcher and the bridge, with a new token, to the file `app` has open now, which
    /// may be the same one opened again. A document without a file has neither.
    fn follow(&mut self, app: &mut impl Studio) -> bool {
        self.path = app.file().map(Path::to_path_buf);
        self.reload_failed = false;
        self.watcher = None;
        let old = self.bridge.take();
        let Some(path) = &self.path else {
            return false;
        };
        let mut failed = None;
        let wake = self.wake.clone();
        match LiveWatcher::spawn(path, move || drop(wake.send(Wake::File))) {
            Ok(watcher) => self.watcher = Some(watcher),
            Err(err) => failed = Some(format!("Auto-reload is off: {err}")),
        }
        // The file may have changed since it was read.
        self.check = true;
        if self.with_bridge {
            self.shared = Arc::new(RwLock::new(snapshot(app)));
            let (shared, wake) = (self.shared.clone(), self.wake.clone());
            let started = match old {
                Some(bridge) => bridge.rotate(path, shared),
                None => StudioBridge::start(APP, path, shared, move |request| {
                    drop(wake.send(Wake::Goto(request)));
                }),
            };
            match started {
                Ok(bridge) => self.bridge = Some(bridge),
                Err(err) => failed = Some(format!("Agent bridge is off: {err}")),
            }
        }
        let said = failed.is_some();
        failed.into_iter().for_each(|status| app.say(status));
        said
    }

    /// Reloads a file that changed on disk, unless unsaved edits or an action under way wait.
    fn sync(&mut self, app: &mut impl Studio) -> bool {
        let mut redraw = false;
        if std::mem::take(&mut self.check) {
            redraw = app.check_file();
            self.reload_failed = false;
        }
        if app.changed_on_disk() && !self.reload_failed && app.busy().is_none() {
            self.reload_failed = !app.reload_file();
            redraw = true;
        }
        redraw
    }

    fn goto(&mut self, app: &mut impl Studio, request: GotoRequest) -> bool {
        if !request.is_active() {
            return false;
        }
        if let Some(reason) = app.busy() {
            request.reject(reason);
            return false;
        }
        // The target is a path in the file as it is now, without waiting for the watcher.
        self.check = true;
        let mut redraw = self.sync(app);
        let mut current = !app.changed_on_disk();
        if current && app.disk().save_conflicts() {
            // A version dismissed for unsaved edits that have been undone since.
            current = app.reload_file();
            redraw = true;
        }
        let answer = if !current {
            Err("reload_failed")
        } else if request.is_active() {
            let target = request.payload["target"].as_str().ok_or("invalid_target");
            target.and_then(|target| app.go_to(target))
        } else {
            Err("studio_busy")
        };
        redraw |= answer.is_ok();
        if redraw {
            app.settle();
            app.refresh();
        }
        // An agent may read the selection as soon as it has the answer.
        self.publish(app);
        match answer {
            Ok(at) => request.accept(json!({ "target": at })),
            Err(reason) => request.reject(reason),
        }
        redraw
    }
}

fn snapshot(app: &impl Studio) -> SelectionSnapshot {
    let file = app.file().unwrap_or(Path::new(""));
    let file = std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf());
    SelectionSnapshot {
        app: APP.into(),
        file: crate::ops::shown(&file),
        dirty: app.unsaved(),
        selection: app.selection(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wakeup_ends_the_wait_and_is_kept_for_the_next_tick() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.docx");
        std::fs::write(&path, "a").unwrap();
        let mut live = LiveStudio::new(false);
        live.watcher = Some(LiveWatcher::spawn(&path, || {}).unwrap());
        let long = Duration::from_secs(10);
        let nothing = |step| {
            std::thread::sleep(step);
            Ok(false)
        };
        let wake = live.wake.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            wake.send(Wake::File)
        });
        let started = Instant::now();
        assert!(!live.wait(long, nothing).unwrap());
        assert!(started.elapsed() < long / 10);
        assert_eq!(live.early.len(), 1);
        assert!(live.wait(long, |_| Ok(true)).unwrap(), "input goes first");
        live.early.clear();
        assert!(!live.wait(Duration::from_millis(20), nothing).unwrap());
    }
}
