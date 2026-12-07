//! Campfire — local multi-server manager.
//!
//! Targets egui/eframe 0.35: the app entry point is `App::ui(&mut Ui, ..)` and
//! panels use the unified `egui::Panel` type shown into a `&mut Ui`. Rendering
//! lives in the `ui` module; this file owns state and applies actions.

mod ansi;
mod cargo_project;
mod fs_util;
mod git;
mod glass;
mod go_project;
mod gradle;
#[cfg(test)]
mod group_flow_tests;
mod metrics;
mod model;
mod port;
mod process;
mod project;
mod search;
mod store;
mod system;
mod theme;
mod ui;

use eframe::egui;
use model::{ServerConfig, ServerGroup};
use process::kill_tree;
use process::running::{RunningProcess, Status};
use process::runtime_state::{self, RuntimeEntry};
use process::shutdown;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use ui::Action;
use ui::editor::{EditorForm, EditorOutcome};
use ui::workspaces::Workspaces;

fn main() -> eframe::Result<()> {
    // One instance at a time: a second one would adopt this one's servers
    // through the shared running.json and kill them on close.
    let Some(_instance_lock) = process::instance_lock::acquire() else {
        // Windows happily launches an exe twice, so say why this one quits.
        // On macOS LaunchServices already de-dupes the bundle (and rfd's
        // dialog can't show before the app's event loop exists), so a log
        // line is all that's needed.
        #[cfg(windows)]
        rfd::MessageDialog::new()
            .set_title("Campfire")
            .set_description("Campfire is already running.")
            .set_level(rfd::MessageLevel::Warning)
            .show();
        eprintln!("campfire: another instance is already running; exiting");
        return Ok(());
    };

    // Relay signal-based termination (SIGTERM/SIGINT/…) to our server groups,
    // since a signal skips the Drop that normally kills them on window close.
    shutdown::install_handler();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Campfire")
        .with_inner_size([1024.0, 640.0])
        .with_min_inner_size([720.0, 480.0]);
    if let Ok(icon) =
        eframe::icon_data::from_png_bytes(include_bytes!("../assets/images/logo-mac.png"))
    {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };

    eframe::run_native(
        "Campfire",
        options,
        Box::new(|cc| {
            egui_extras::install_image_loaders(&cc.egui_ctx);
            theme::setup(&cc.egui_ctx);
            glass::init(cc)?;
            Ok(Box::new(CampfireApp::new(cc.egui_ctx.clone())))
        }),
    )
}

/// How long a graceful stop waits for a server to exit on its own before the
/// group is force-killed. Long enough for a framework's shutdown hooks to run —
/// draining connections, closing pools — and print their logs (Spring Boot's
/// graceful shutdown, etc.), which a shorter window would cut off. This bounds
/// only a UI-initiated Stop/Restart; closing the app force-kills at once via
/// `Drop`, and pressing Stop again during the wait escalates immediately.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// How long a Restart waits, beyond `STOP_GRACE`, for the old server to release
/// its port before relaunching anyway. The spawned command can report `Stopped`
/// while the app it ran is still shutting down in another process group (Gradle
/// forks its daemon, and the daemon the app, outside Campfire's group).
const RESTART_PORT_WAIT: Duration = Duration::from_secs(10);

/// Sidebar layout: `egui::Panel::show_switched` cross-fades between the full
/// card list (`SIDEBAR_DEFAULT_WIDTH`, resizable down to `SIDEBAR_MIN_WIDTH`) and
/// a `SIDEBAR_RAIL_WIDTH` rail of per-server status dots. Dragging the resize bar
/// in past the rail's width collapses it; pulling the rail's edge back out
/// expands it. egui shares one resize handle across both, so a single drag can
/// do either, and it drives the `is_expanded` flag for us.
const SIDEBAR_DEFAULT_WIDTH: f32 = 240.0;
/// The narrowest width at which the header (title, count, three icon buttons)
/// and the card rows still lay out cleanly; below it the drag snaps straight to
/// the rail, so there is no half-broken in-between.
const SIDEBAR_MIN_WIDTH: f32 = 232.0;
const SIDEBAR_RAIL_WIDTH: f32 = 44.0;
/// How long the sidebar collapse/expand slide takes. Longer than egui's 0.2 s
/// default so this wide panel eases smoothly instead of snapping; scoped to the
/// panel so hover and other feedback keep the snappy default.
const SIDEBAR_SLIDE_TIME: f32 = 0.35;

/// How long a toast stays before fading out.
const TOAST_LIFETIME: Duration = Duration::from_secs(4);

/// A transient notification, shown as a banner sliding in from the top.
struct Toast {
    title: String,
    text: String,
    until: std::time::Instant,
}

impl Toast {
    /// A banner titled with the app name.
    fn new(text: impl Into<String>) -> Self {
        Self::titled("Campfire", text)
    }

    /// A banner with its own title (e.g. "Crashed", "Ready").
    fn titled(title: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            text: text.into(),
            until: std::time::Instant::now() + TOAST_LIFETIME,
        }
    }
}

/// Root application state.
struct CampfireApp {
    config_path: Option<PathBuf>,
    servers: Vec<ServerConfig>,
    groups: Vec<ServerGroup>,
    group_editor: Option<ServerGroup>,
    /// Live processes, keyed by `ServerConfig::id`.
    running: HashMap<String, RunningProcess>,
    /// Open add/edit form, if any.
    editor: Option<EditorForm>,
    /// The workspace tabs and their log-pane splits (mutable UI state; process
    /// data stays in `running`).
    workspaces: Workspaces,
    /// Transient toast (e.g. a port conflict that blocked a start): the text
    /// and when it expires. Rendered floating bottom-center, fading in/out.
    toast: Option<Toast>,
    /// Servers awaiting a restart once their current process has terminated
    /// and their port is free, each with the deadline after which it relaunches
    /// regardless (and `start_server` reports the port conflict).
    restart_pending: HashMap<String, Instant>,
    /// Cached per-server CPU/memory usage.
    metrics: metrics::Metrics,
    /// Whether the help modal is open.
    show_help: bool,
    /// Id of the server awaiting delete confirmation while the confirm dialog is
    /// open. Both the sidebar context menu and the editor's Delete button set
    /// this; the actual removal happens only on explicit confirm.
    pending_delete: Option<String>,
    /// The app mark for the notification banner, loaded on first use.
    logo: Option<egui::TextureHandle>,
    /// Servers currently running, mirrored to disk so a force-killed instance
    /// can reconcile orphaned processes on the next launch. Keyed by server id.
    runtime: HashMap<String, RuntimeEntry>,
    /// Cached path of the runtime-state file (`running.json`), if resolvable.
    runtime_path: Option<PathBuf>,
    /// Whether the sidebar (project list) is collapsed to give the log area the
    /// full width. Session-only; not persisted.
    sidebar_collapsed: bool,
    /// The workspace dock's screen rect from the previous frame. The sidebar
    /// renders first each frame and needs it to tell a card drag released over
    /// the dock (a drop) apart from a reorder within the list.
    dock_rect: Option<egui::Rect>,
    /// Servers with a `git pull` in flight. A second pull in the same repo
    /// would only fail on git's `index.lock`, so repeat clicks are ignored.
    pulling: HashSet<String>,
    /// Finished `git pull` runs, sent from their background threads.
    git_tx: mpsc::Sender<git::PullResult>,
    git_rx: mpsc::Receiver<git::PullResult>,
}

impl CampfireApp {
    fn new(ctx: egui::Context) -> Self {
        Self::load(ctx, store::config_path().ok(), runtime_state::state_path())
    }

    fn load(
        ctx: egui::Context,
        config_path: Option<PathBuf>,
        runtime_path: Option<PathBuf>,
    ) -> Self {
        let config = match config_path
            .as_deref()
            .ok_or(store::StoreError::NoConfigDir)
            .and_then(store::load_from)
        {
            Ok(doc) => doc,
            Err(err) => {
                eprintln!("campfire: could not load config, starting empty ({err})");
                store::ConfigDoc::default()
            }
        };
        let servers = config.servers;

        // Reconcile processes a previous instance left running without getting to
        // run Drop (force-kill / crash). A server whose config still exists is
        // adopted as a recovered "running" card (stop/restart, but no live logs);
        // one whose config was deleted is simply stopped to free its port.
        let mut running: HashMap<String, RunningProcess> = HashMap::new();
        let mut runtime: HashMap<String, RuntimeEntry> = HashMap::new();
        let mut toast = None;

        if let Some(path) = &runtime_path {
            let orphans = runtime_state::confirmed_orphans(&runtime_state::load_from(path));
            let mut stopped = 0usize;
            for entry in orphans {
                if servers.iter().any(|s| s.id == entry.server_id) {
                    let ctx = ctx.clone();
                    let proc = RunningProcess::adopt(&entry, move || ctx.request_repaint());
                    shutdown::register(entry.pid);
                    running.insert(entry.server_id.clone(), proc);
                    runtime.insert(entry.server_id.clone(), entry);
                } else {
                    // Config was deleted, so the user wants this gone: SIGKILL
                    // frees the port for certain (no grace is owed, and a trapped
                    // graceful signal would leak it) — and a dead PID needs no
                    // re-tracking.
                    kill_tree::tree_kill(entry.pid, kill_tree::Signal::Kill);
                    stopped += 1;
                }
            }
            // Persist the reconciled set: adopted entries kept, stopped ones gone.
            let entries: Vec<RuntimeEntry> = runtime.values().cloned().collect();
            let _ = runtime_state::save_to(path, &entries);
            toast = reconcile_notice(running.len(), stopped).map(Toast::new);
        }

        // Workspaces are session-only, but a launch that recovered running
        // servers opens their logs right away (sidebar order, up to the pane
        // cap) so nothing has to be dragged out again.
        let mut workspaces = Workspaces::new();
        for server in servers.iter().filter(|s| running.contains_key(&s.id)) {
            if workspaces.active_mut().open_auto(&server.id).is_some() {
                break;
            }
        }

        let (git_tx, git_rx) = mpsc::channel();
        Self {
            config_path,
            servers,
            groups: config.groups,
            group_editor: None,
            running,
            editor: None,
            pending_delete: None,
            workspaces,
            toast,
            restart_pending: HashMap::new(),
            metrics: metrics::Metrics::new(),
            show_help: false,
            logo: None,
            runtime,
            runtime_path,
            sidebar_collapsed: false,
            dock_rect: None,
            pulling: HashSet::new(),
            git_tx,
            git_rx,
        }
    }

    fn start_server(&mut self, id: &str, ctx: egui::Context) {
        if let Err(error) = self.launch_server(id, ctx) {
            self.toast = Some(Toast::new(error));
        }
    }

    fn launch_server(&mut self, id: &str, ctx: egui::Context) -> Result<(), String> {
        if self.restart_pending.contains_key(id)
            || self.running.get(id).is_some_and(|p| !p.is_terminal())
        {
            return Ok(());
        }
        let Some(server) = self.servers.iter().find(|s| s.id == id).cloned() else {
            return Ok(());
        };
        if let Some(port) = server.port {
            if self
                .running
                .values()
                .any(|p| p.port() == Some(port) && p.status() == &Status::Starting)
            {
                return Err(format!(
                    "Can't start '{}': another project is starting on port {port}.",
                    server.name
                ));
            }
            if !port::is_port_free(port) {
                return Err(format!(
                    "Can't start '{}': port {port} is already in use.",
                    server.name
                ));
            }
        }
        let wake = move || ctx.request_repaint();
        let proc = RunningProcess::spawn(&server, wake)
            .map_err(|err| format!("Failed to start '{}': {err}", server.name))?;
        self.track_running(&server, proc.pid());
        self.running.insert(server.id, proc);
        Ok(())
    }

    fn start_group(&mut self, id: &str, ctx: egui::Context) {
        let Some(group) = self.groups.iter().find(|g| g.id == id) else {
            return;
        };
        let members: Vec<_> = self
            .servers
            .iter()
            .filter(|s| group.members.contains(&s.id))
            .map(|s| s.id.clone())
            .collect();
        if let Some(id) = group.open_log.as_ref().filter(|id| members.contains(id)) {
            self.workspaces.active_mut().show_log(id);
        }
        let errors: Vec<_> = members
            .iter()
            .filter_map(|id| self.launch_server(id, ctx.clone()).err())
            .collect();
        if !errors.is_empty() {
            self.toast = Some(Toast::new(errors.join("\n")));
        }
    }

    fn apply_action(&mut self, action: Action, ctx: egui::Context) {
        match action {
            Action::Start(id) => self.start_server(&id, ctx),
            Action::StartGroup(id) => self.start_group(&id, ctx),
            Action::ToggleGroup(id) => {
                if let Some(group) = self.groups.iter_mut().find(|g| g.id == id) {
                    group.collapsed = !group.collapsed;
                    self.persist();
                }
            }
            Action::EditGroup(id) => {
                self.group_editor = match id {
                    Some(id) => self.groups.iter().find(|g| g.id == id).cloned(),
                    None => Some(ServerGroup::new()),
                };
            }
            Action::Stop(id) => {
                if let Some(proc) = self.running.get_mut(&id) {
                    proc.stop(STOP_GRACE);
                }
            }
            Action::Restart(id) => {
                if self.restart_pending.contains_key(&id) {
                    return;
                }
                let active = self.running.get(&id).is_some_and(|p| !p.is_terminal());
                if active {
                    if let Some(proc) = self.running.get_mut(&id) {
                        proc.stop(STOP_GRACE);
                    }
                    let deadline = Instant::now() + STOP_GRACE + RESTART_PORT_WAIT;
                    self.restart_pending.insert(id, deadline);
                } else {
                    self.start_server(&id, ctx);
                }
            }
            Action::Duplicate(id) => {
                // Insert the copy without changing the selection, so a
                // right-click-duplicate leaves the current view in place.
                if let Some(src) = self.servers.iter().find(|s| s.id == id) {
                    let copy = src.duplicate();
                    self.servers.push(copy);
                    self.persist();
                }
            }
            Action::Delete(id) => self.pending_delete = Some(id),
            Action::ClearLogs(id) => {
                if let Some(proc) = self.running.get_mut(&id) {
                    proc.clear_logs();
                }
            }
            Action::GitPull(id) => {
                if let Some(server) = self.servers.iter().find(|s| s.id == id)
                    && self.pulling.insert(id)
                {
                    self.toast = Some(Toast::titled(
                        "Git pull",
                        format!("Pulling '{}'…", server.name),
                    ));
                    git::spawn_pull(server, self.git_tx.clone(), move || ctx.request_repaint());
                }
            }
            Action::OpenLog(id) => {
                if let Some(notice) = self.workspaces.active_mut().open_auto(&id) {
                    self.toast = Some(Toast::new(notice));
                }
            }
            Action::ShowLog(id) => self.workspaces.active_mut().show_log(&id),
            Action::Reorder { from, to } => self.reorder_servers(from, to),
            Action::OpenNew => self.editor = Some(EditorForm::new_server()),
            Action::OpenEdit(id) => {
                if let Some(server) = self.servers.iter().find(|s| s.id == id) {
                    self.editor = Some(EditorForm::from_config(server));
                }
            }
            Action::OpenHelp => self.show_help = true,
            Action::ToggleSidebar => self.sidebar_collapsed = !self.sidebar_collapsed,
        }
    }

    fn apply_editor_outcome(&mut self, outcome: EditorOutcome) {
        match outcome {
            EditorOutcome::None => {}
            EditorOutcome::Cancel => self.editor = None,
            EditorOutcome::Save(config) => {
                match self.servers.iter_mut().find(|s| s.id == config.id) {
                    Some(existing) => *existing = config,
                    None => self.servers.push(config),
                }
                self.persist();
                self.editor = None;
            }
            EditorOutcome::Delete(id) => {
                // Defer to the shared confirm dialog; close the editor first so
                // the confirmation isn't stacked on top of it.
                self.pending_delete = Some(id);
                self.editor = None;
            }
        }
    }

    /// Remove a server: drop its process (`Drop` force-kills the group), clear
    /// runtime + signal-registry tracking, remove it from config, deselect it
    /// if it was selected, and persist. Shared by the editor's Delete button
    /// and the sidebar context menu's Delete.
    fn delete_server(&mut self, id: &str) {
        self.restart_pending.remove(id);
        for group in &mut self.groups {
            group.remove_member(id);
        }
        self.groups.retain(|g| !g.members.is_empty());
        self.running.remove(id); // dropped -> Drop force-kills the group
        self.untrack_running(id); // clear runtime + signal registry now
        self.servers.retain(|s| s.id != id);
        self.workspaces.close_server_everywhere(id); // drop its panes everywhere
        self.persist();
    }

    /// Render the delete-confirmation modal when a delete is pending, and apply
    /// the choice. The server is removed only on explicit confirm; click-away or
    /// Esc cancels. If the pending server vanished meanwhile, the state is
    /// silently dropped.
    fn render_delete_confirm(&mut self, ctx: &egui::Context) {
        let Some(id) = self.pending_delete.clone() else {
            return;
        };
        let Some(name) = self
            .servers
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.name.clone())
        else {
            self.pending_delete = None;
            return;
        };
        let response = egui::Modal::new(egui::Id::new("confirm_delete"))
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                glass::modal()
                    .show(ui, |ui| ui::confirm::show_delete(ui, &name))
                    .inner
            });
        let outcome = if response.should_close() {
            ui::confirm::ConfirmOutcome::Cancel // click-away / Esc = cancel
        } else {
            response.inner
        };
        match outcome {
            ui::confirm::ConfirmOutcome::None => {}
            ui::confirm::ConfirmOutcome::Cancel => self.pending_delete = None,
            ui::confirm::ConfirmOutcome::Confirm => {
                self.delete_server(&id);
                self.pending_delete = None;
            }
        }
    }

    /// Apply a drag reorder and persist the new order. Persistence is the list's
    /// existing save path, so the on-disk `servers` order is the display order —
    /// no separate ordering field is needed. A no-op move skips the write.
    fn reorder_servers(&mut self, from: usize, to: usize) {
        if move_in_place(&mut self.servers, from, to) {
            self.persist();
        }
    }

    fn persist(&mut self) {
        if let Err(err) = self.save_config(&self.groups) {
            self.toast = Some(Toast::new(format!("Failed to save config: {err}")));
        }
    }

    fn save_config(&self, groups: &[ServerGroup]) -> Result<(), store::StoreError> {
        let doc = store::ConfigDoc {
            servers: self.servers.clone(),
            groups: groups.to_vec(),
            ..store::ConfigDoc::default()
        };
        store::save_to(
            self.config_path
                .as_deref()
                .ok_or(store::StoreError::NoConfigDir)?,
            &doc,
        )
    }

    fn render_group_editor(&mut self, ctx: &egui::Context) {
        use ui::groups::GroupChoice;
        let Some(draft) = &mut self.group_editor else {
            return;
        };
        let Some(choice) = ui::groups::edit(ctx, draft, &self.groups, &self.servers) else {
            return;
        };
        let mut groups = self.groups.clone();
        match choice {
            GroupChoice::Cancel => {
                self.group_editor = None;
                return;
            }
            GroupChoice::Ungroup => groups.retain(|g| g.id != draft.id),
            GroupChoice::Save => {
                draft.name = draft.name.trim().to_owned();
                if let Some(group) = groups.iter_mut().find(|g| g.id == draft.id) {
                    *group = draft.clone();
                } else {
                    groups.push(draft.clone());
                }
            }
        }
        match self.save_config(&groups) {
            Ok(()) => {
                self.groups = groups;
                self.group_editor = None;
            }
            Err(err) => self.toast = Some(Toast::new(format!("Failed to save group: {err}"))),
        }
    }

    /// Record a freshly-spawned server in the runtime state (and persist it), so
    /// it can be recovered if this instance is force-killed. Skips recording if
    /// the process vanished before we could read its start time.
    fn track_running(&mut self, server: &ServerConfig, pid: u32) {
        let Some(start_time) = runtime_state::process_start_time(pid) else {
            // The process exited before we could read its start time (e.g. a
            // command that fails instantly). Nothing to recover; poll() will
            // still surface it as terminal in the UI.
            eprintln!(
                "campfire: '{}' exited before it could be tracked",
                server.name
            );
            return;
        };
        self.runtime.insert(
            server.id.clone(),
            RuntimeEntry {
                server_id: server.id.clone(),
                name: server.name.clone(),
                pid,
                start_time,
                port: server.port,
            },
        );
        shutdown::register(pid);
        self.persist_runtime();
    }

    /// Drop a server from the runtime state (and persist) once its process has
    /// ended — it is no longer an orphan to recover.
    fn untrack_running(&mut self, id: &str) {
        if let Some(entry) = self.runtime.remove(id) {
            shutdown::unregister(entry.pid);
            self.persist_runtime();
        }
    }

    /// Render the transient toast as a top banner: slides in while alive,
    /// slides back out after [`TOAST_LIFETIME`]. Cleared once fully hidden.
    fn render_toast(&mut self, ctx: &egui::Context) {
        let slide_id = egui::Id::new("toast_slide");
        let Some(toast) = &self.toast else {
            // Keep the animation settled at 0 so the next banner slides in.
            ctx.animate_bool_with_time(slide_id, false, ui::banner::SLIDE_TIME);
            return;
        };
        let now = std::time::Instant::now();
        let alive = now < toast.until;
        let progress = ctx.animate_bool_with_time(slide_id, alive, ui::banner::SLIDE_TIME);
        if !alive && progress <= 0.0 {
            self.toast = None;
            return;
        }
        if alive {
            // Wake exactly when the slide-out should start.
            ctx.request_repaint_after(toast.until - now);
        }
        if self.logo.is_none()
            && let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!(
                "../assets/images/logo-mark-64.png"
            ))
        {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            );
            self.logo = Some(ctx.load_texture("logo", image, egui::TextureOptions::LINEAR));
        }
        ui::banner::show(ctx, self.logo.as_ref(), &toast.title, &toast.text, progress);
    }

    /// Rewrite `running.json` from the current in-memory set. Best-effort: a
    /// failure only risks a stale reconcile next launch, so it is logged, not
    /// surfaced as a user-facing error.
    fn persist_runtime(&self) {
        let Some(path) = &self.runtime_path else {
            return;
        };
        let entries: Vec<RuntimeEntry> = self.runtime.values().cloned().collect();
        if let Err(err) = runtime_state::save_to(path, &entries) {
            eprintln!("campfire: could not persist runtime state ({err})");
        }
    }
}

fn before_is_terminal(status: &Status) -> bool {
    matches!(status, Status::Stopped | Status::Crashed { .. })
}

/// Move the element at `from` to insertion index `to`, where `to` is the drop
/// position computed **before** removal (as the drag UI reports it), and adjust
/// for the earlier removal when moving down. Returns whether the order actually
/// changed — an out-of-range or in-place move leaves the vec untouched, so the
/// caller can skip persisting.
fn move_in_place<T>(items: &mut Vec<T>, from: usize, to: usize) -> bool {
    if from >= items.len() {
        return false;
    }
    // Dropping just above or just below yourself lands in the same slot; after
    // accounting for the removal shift, that is `insert == from` — a no-op.
    let insert = (if from < to { to.saturating_sub(1) } else { to }).min(items.len() - 1);
    if insert == from {
        return false;
    }
    let item = items.remove(from);
    items.insert(insert, item);
    true
}

/// One-line summary of what startup reconcile did, or `None` if nothing was
/// recovered or stopped. `recovered` orphans became running cards; `stopped`
/// ones (whose config was gone) were killed to free their ports.
fn reconcile_notice(recovered: usize, stopped: usize) -> Option<String> {
    match (recovered, stopped) {
        (0, 0) => None,
        (r, 0) => Some(format!(
            "Recovered {r} running project(s) from a previous session."
        )),
        (0, s) => Some(format!(
            "Stopped {s} orphaned project(s) from a previous session."
        )),
        (r, s) => Some(format!(
            "Recovered {r} running project(s) and stopped {s} orphan(s) from a previous session."
        )),
    }
}

impl eframe::App for CampfireApp {
    // eframe's default clear color is near-black; a panel resize drag can leave
    // a sliver of the surface uncovered for a frame, which then flashes black.
    // Clearing to the canvas color makes any such gap invisible.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::CANVAS_FILL.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Drive live processes: drain logs, detect exit, escalate shutdown.
        // A crash is announced with a toast (the card's red dot alone is easy
        // to miss); so is a server becoming ready on its port.
        let mut notices: Vec<(&'static str, String)> = Vec::new();
        for (id, proc) in self.running.iter_mut() {
            let before = proc.status().clone();
            proc.poll();
            let name = || {
                self.servers
                    .iter()
                    .find(|s| s.id == *id)
                    .map(|s| s.name.as_str())
                    .unwrap_or(id)
            };
            match (before, proc.status()) {
                (Status::Starting, Status::Running) => {
                    let secs = proc
                        .started_at()
                        .elapsed()
                        .unwrap_or_default()
                        .as_secs_f32();
                    notices.push(("Ready", format!("'{}' is up ({secs:.1}s).", name())));
                }
                (before, Status::Crashed { code }) if !before_is_terminal(&before) => {
                    let exit = code.map(|c| format!(" (exit {c})")).unwrap_or_default();
                    notices.push(("Crashed", format!("'{}' exited{exit}.", name())));
                }
                _ => {}
            }
        }
        while let Ok(pull) = self.git_rx.try_recv() {
            self.pulling.remove(&pull.server_id);
            let name = self
                .servers
                .iter()
                .find(|s| s.id == pull.server_id)
                .map_or(pull.server_id.as_str(), |s| s.name.as_str());
            match pull.outcome {
                Ok(summary) => notices.push(("Git pull", format!("'{name}': {summary}"))),
                Err(reason) => notices.push(("Git pull failed", format!("'{name}': {reason}"))),
            }
        }
        // Several in one frame share a banner (there is only one slot).
        match notices.as_slice() {
            [] => {}
            [(title, text)] => self.toast = Some(Toast::titled(*title, text.clone())),
            many => {
                let text = many
                    .iter()
                    .map(|(_, t)| t.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                self.toast = Some(Toast::new(text));
            }
        }

        // Keep the persisted runtime state accurate: drop entries whose process
        // has ended, so the orphan set recovered next launch stays correct.
        if !self.runtime.is_empty() {
            let ended: Vec<String> = self
                .runtime
                .keys()
                .filter(|id| self.running.get(*id).is_none_or(|p| p.is_terminal()))
                .cloned()
                .collect();
            for id in ended {
                self.untrack_running(&id);
            }
        }

        self.metrics.refresh(&self.running);
        if !self.restart_pending.is_empty() || self.running.values().any(|p| !p.is_terminal()) {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }

        // Complete restarts whose old process has terminated and released its port.
        if !self.restart_pending.is_empty() {
            let now = Instant::now();
            let ready: Vec<String> = self
                .restart_pending
                .iter()
                .filter(|&(id, &deadline)| {
                    let terminated = self.running.get(id).is_none_or(|p| p.is_terminal());
                    let port = self
                        .servers
                        .iter()
                        .find(|s| s.id == *id)
                        .and_then(|s| s.port);
                    terminated && (now >= deadline || port.is_none_or(port::is_port_free))
                })
                .map(|(id, _)| id.clone())
                .collect();
            let ctx = ui.ctx().clone();
            for id in ready {
                self.restart_pending.remove(&id);
                self.running.remove(&id);
                self.start_server(&id, ctx.clone());
            }
        }

        let dup_ports = port::duplicate_config_ports(&self.servers);
        let mut action: Option<Action> = None;

        // Cmd/Ctrl+B: the top-bar sidebar button's shortcut, same Action.
        if ui.input_mut(|i| {
            i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::B,
            ))
        }) {
            action = Some(Action::ToggleSidebar);
        }

        glass::show_backdrop(ui);
        // Transparent panel frames preserve the shared backdrop between blocks.
        // There is no top bar — the window title already says "Campfire", so
        // the running count and help live in the sidebar header instead.
        // Snapshot the active workspace's focus into a local, so `View`
        // doesn't borrow `workspaces` — it must stay free for the dock's
        // mutable render below.
        let focused = self.workspaces.active().focused().map(str::to_owned);
        let active = self.running.values().filter(|p| !p.is_terminal()).count();
        let view = ui::View {
            active,
            groups: &self.groups,
            restart_pending: &self.restart_pending,
            servers: &self.servers,
            running: &self.running,
            dup_ports: &dup_ports,
            focused: focused.as_deref(),
            metrics: &self.metrics,
        };
        // Sidebar: `show_switched` cross-fades between the full card list and a
        // slim rail of per-server status dots, and drives both directions by
        // dragging the shared resize bar — squeeze it past the rail's width to
        // collapse, pull the rail's edge back out to expand. The rail's reopen
        // button is an additional way in, via `Action::ToggleSidebar`.
        let was_collapsed = self.sidebar_collapsed;
        let mut expanded = !was_collapsed;
        let margin = egui::Margin {
            left: 12,
            right: 4,
            top: 12,
            bottom: 12,
        };
        let collapsed_panel = egui::Panel::left("sidebar_rail")
            .resizable(true)
            .exact_size(SIDEBAR_RAIL_WIDTH)
            .frame(theme::canvas_frame(margin))
            .show_separator_line(false);
        let expanded_panel = egui::Panel::left("server_list")
            .resizable(true)
            .default_size(SIDEBAR_DEFAULT_WIDTH)
            .size_range(SIDEBAR_MIN_WIDTH..=420.0)
            .frame(theme::canvas_frame(margin))
            .show_separator_line(false);
        let mut drag = ui::SidebarDrag::default();
        let last_dock_rect = self.dock_rect;
        theme::with_accent_resize_indicator(ui, |ui| {
            // `show_switched` slides via the global `animation_time`; bump it just
            // for this call (restored right after) so the collapse/expand eases
            // smoothly, while hover and other feedback keep the snappy default.
            let ctx = ui.ctx().clone();
            let saved_anim = ctx.global_style().animation_time;
            ctx.all_styles_mut(|s| s.animation_time = SIDEBAR_SLIDE_TIME);
            egui::Panel::show_switched(
                ui,
                &mut expanded,
                collapsed_panel,
                expanded_panel,
                |ui, is_expanded| {
                    if is_expanded {
                        drag = ui::server_list::show(ui, &view, &mut action, last_dock_rect);
                    } else {
                        ui::server_list::rail(ui, &view, &mut action);
                    }
                },
            );
            ctx.all_styles_mut(|s| s.animation_time = saved_anim);
        });
        let central = egui::CentralPanel::default()
            .frame(theme::canvas_frame(egui::Margin {
                left: 4,
                right: 12,
                top: 12,
                bottom: 12,
            }))
            .show(ui, |ui| self.workspaces.show(ui, &view, &mut action, &drag));
        let (dock_rect, drop_notice) = central.inner;
        self.dock_rect = Some(dock_rect);
        if let Some(notice) = drop_notice {
            self.toast = Some(Toast::new(notice));
        }

        if let Some(action) = action {
            self.apply_action(action, ui.ctx().clone());
        }
        // A resize-bar drag flips `expanded` directly; honor that over the
        // pre-frame state. A flip means `expanded` now equals the old collapsed
        // flag. The rail's reopen button instead flips state through
        // `Action::ToggleSidebar` above, and reaches here as a no-op (no flip).
        if expanded == was_collapsed {
            self.sidebar_collapsed = !expanded;
        }

        if self.editor.is_some() {
            let mut outcome = EditorOutcome::None;
            if let Some(form) = &mut self.editor {
                let self_running = form
                    .editing_id()
                    .and_then(|id| self.running.get(id))
                    .is_some_and(|p| !p.is_terminal());
                let response = egui::Modal::new(egui::Id::new("server_editor"))
                    .frame(egui::Frame::NONE)
                    .show(ui.ctx(), |ui| {
                        glass::modal()
                            .show(ui, |ui| {
                                ui::editor::show(ui, form, &self.servers, self_running)
                            })
                            .inner
                    });
                let dismissed = response.should_close();
                outcome = response.inner;
                if dismissed && matches!(outcome, EditorOutcome::None) {
                    outcome = form.request_close();
                }
            }
            self.apply_editor_outcome(outcome);
        }

        if self.show_help {
            let response = egui::Modal::new(egui::Id::new("help"))
                .frame(egui::Frame::NONE)
                .show(ui.ctx(), |ui| glass::modal().show(ui, ui::help::show).inner);
            if response.should_close() || response.inner {
                self.show_help = false;
            }
        }

        self.render_delete_confirm(ui.ctx());
        self.render_group_editor(ui.ctx());
        self.render_toast(ui.ctx());
    }
}

#[cfg(test)]
mod tests {
    use super::move_in_place;

    #[test]
    fn move_down_lands_before_the_drop_target() {
        let mut v = vec![0, 1, 2, 3];
        assert!(move_in_place(&mut v, 0, 2));
        assert_eq!(v, vec![1, 0, 2, 3]);
    }

    #[test]
    fn move_to_end() {
        let mut v = vec![0, 1, 2, 3];
        assert!(move_in_place(&mut v, 0, 4));
        assert_eq!(v, vec![1, 2, 3, 0]);
    }

    #[test]
    fn move_up_to_front() {
        let mut v = vec![0, 1, 2, 3];
        assert!(move_in_place(&mut v, 3, 0));
        assert_eq!(v, vec![3, 0, 1, 2]);
    }

    #[test]
    fn dropping_onto_self_is_a_noop() {
        let mut v = vec![0, 1, 2, 3];
        assert!(!move_in_place(&mut v, 1, 1));
        assert_eq!(v, vec![0, 1, 2, 3]);
    }

    #[test]
    fn dropping_just_below_self_is_a_noop() {
        // `to = from + 1` is the slot right after the item — the same position.
        let mut v = vec![0, 1, 2, 3];
        assert!(!move_in_place(&mut v, 1, 2));
        assert_eq!(v, vec![0, 1, 2, 3]);
    }

    #[test]
    fn out_of_range_from_is_ignored() {
        let mut v = vec![0, 1, 2];
        assert!(!move_in_place(&mut v, 5, 0));
        assert_eq!(v, vec![0, 1, 2]);
    }
}
