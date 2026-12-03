use super::*;
use eframe::App;
use egui::{Event, Pos2};

fn frame(app: &mut CampfireApp, ctx: &egui::Context, events: Vec<Event>) -> egui::FullOutput {
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                Pos2::ZERO,
                egui::vec2(1024.0, 640.0),
            )),
            events,
            ..Default::default()
        },
        |ui| app.ui(ui, &mut eframe::Frame::_new_kittest()),
    )
}

fn label(output: &egui::FullOutput, text: &str) -> Option<egui::Rect> {
    fn find(shape: &egui::Shape, text: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect()),
            egui::Shape::Vec(shapes) => shapes.iter().rev().find_map(|s| find(s, text)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .rev()
        .find_map(|s| find(&s.shape, text))
}

fn click(app: &mut CampfireApp, ctx: &egui::Context, pos: Pos2) {
    frame(app, ctx, vec![Event::PointerMoved(pos)]);
    for pressed in [true, false] {
        frame(
            app,
            ctx,
            vec![Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }],
        );
    }
}

fn click_label(app: &mut CampfireApp, ctx: &egui::Context, text: &str) {
    let screen = frame(app, ctx, vec![]);
    let pos = label(&screen, text)
        .unwrap_or_else(|| panic!("missing label {text}"))
        .center();
    click(app, ctx, pos);
}

fn test_project(name: &str) -> ServerConfig {
    let mut s = ServerConfig::from_preset(name, std::env::temp_dir(), model::Preset::Custom);
    s.id = name.into();
    s.command = if cfg!(windows) {
        "ping -n 45 127.0.0.1"
    } else {
        "exec sleep 45"
    }
    .into();
    s
}

#[test]
fn create_fold_start_and_restart_a_group_through_the_app() {
    let dir = std::env::temp_dir().join(format!("campfire-group-{}", uuid::Uuid::new_v4()));
    let path = dir.join("servers.toml");
    let ctx = egui::Context::default();
    theme::setup(&ctx);
    egui_extras::install_image_loaders(&ctx);
    let config = store::ConfigDoc {
        servers: ["admin-web", "admin-api", "admin-api test"]
            .map(test_project)
            .to_vec(),
        ..Default::default()
    };
    store::save_to(&path, &config).unwrap();
    let mut app = CampfireApp::load(ctx.clone(), Some(path.clone()), None);
    frame(&mut app, &ctx, vec![]);
    let screen = frame(&mut app, &ctx, vec![]);
    let header = label(&screen, "Projects").unwrap();
    click(&mut app, &ctx, egui::pos2(213.0, header.center().y));
    click_label(&mut app, &ctx, "New group");
    frame(&mut app, &ctx, vec![]);
    click_label(&mut app, &ctx, "e.g. Admin");
    frame(&mut app, &ctx, vec![Event::Text("Admin".into())]);
    click_label(&mut app, &ctx, "admin-web");
    click_label(&mut app, &ctx, "admin-api");
    click_label(&mut app, &ctx, "Keep current");
    click_label(&mut app, &ctx, "admin-api");
    app.config_path = Some(path.join("invalid-parent"));
    click_label(&mut app, &ctx, "Save");
    assert!(app.group_editor.is_some());
    assert!(app.groups.is_empty());
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .text
            .contains("Failed to save group")
    );
    app.config_path = Some(path.clone());
    click_label(&mut app, &ctx, "Save");
    let saved = store::load_from(&path).unwrap();
    assert_eq!(saved.groups.len(), 1);
    let group = &saved.groups[0];
    assert_eq!(group.members.len(), 2);
    assert_eq!(group.open_log.as_deref(), Some("admin-api"));

    click_label(&mut app, &ctx, "Admin");
    let folded = frame(&mut app, &ctx, vec![]);
    assert!(label(&folded, "admin-web").is_none());
    assert!(label(&folded, "admin-api test").is_some());
    assert!(store::load_from(&path).unwrap().groups[0].collapsed);
    app.apply_action(Action::Start("admin-web".into()), ctx.clone());
    let web_pid = app.running["admin-web"].pid();
    let folded = frame(&mut app, &ctx, vec![]);
    let count = label(&folded, "1/2").unwrap();
    click(
        &mut app,
        &ctx,
        egui::pos2(count.right() + 16.0, count.center().y),
    );
    assert_eq!(app.running.len(), 2);
    assert_eq!(app.running["admin-web"].pid(), web_pid);
    assert_eq!(app.workspaces.active().focused(), Some("admin-api"));
    let old_api = app.running["admin-api"].pid();
    click_label(&mut app, &ctx, "Restart");
    let deadline = Instant::now() + Duration::from_secs(15);
    while app.running["admin-api"].pid() == old_api {
        assert!(Instant::now() < deadline, "API restart did not complete");
        std::thread::sleep(Duration::from_millis(20));
        frame(&mut app, &ctx, vec![]);
    }
    assert_eq!(app.running["admin-web"].pid(), web_pid);
    assert!(!app.running.contains_key("admin-api test"));
    assert_eq!(app.workspaces.active().focused(), Some("admin-api"));
    let api_pid = app.running["admin-api"].pid();
    app.apply_action(Action::EditGroup(Some(group.id.clone())), ctx.clone());
    frame(&mut app, &ctx, vec![]);
    click_label(&mut app, &ctx, "Ungroup");
    assert!(store::load_from(&path).unwrap().groups.is_empty());
    assert_eq!(app.running["admin-api"].pid(), api_pid);
    assert_eq!(app.running["admin-web"].pid(), web_pid);
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn group_start_reports_port_failures_and_retries_only_missing_members() {
    let dir = std::env::temp_dir().join(format!("campfire-group-{}", uuid::Uuid::new_v4()));
    let path = dir.join("servers.toml");
    let occupied = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = occupied.local_addr().unwrap().port();
    let mut api = test_project("api");
    api.port = Some(port);
    let mut other_api = test_project("other-api");
    other_api.port = Some(port);
    let mut group = ServerGroup::new();
    group.name = "Admin".into();
    group.members = ["api", "other-api", "web"].map(String::from).into();
    let id = group.id.clone();
    let config = store::ConfigDoc {
        servers: vec![api, other_api, test_project("web")],
        groups: vec![group],
        ..Default::default()
    };
    store::save_to(&path, &config).unwrap();
    let ctx = egui::Context::default();
    let mut app = CampfireApp::load(ctx.clone(), Some(path), None);
    app.apply_action(Action::StartGroup(id.clone()), ctx.clone());
    let message = &app.toast.as_ref().unwrap().text;
    assert!(message.contains("'api'") && message.contains("'other-api'"));
    assert_eq!(app.running.len(), 1);
    let web_pid = app.running["web"].pid();
    drop(occupied);
    app.apply_action(Action::StartGroup(id), ctx);
    assert_eq!(app.running.len(), 2);
    assert!(app.running.contains_key("api"));
    assert_eq!(app.running["web"].pid(), web_pid);
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .text
            .contains("another project is starting")
    );
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}
