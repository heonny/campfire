use super::{modal_scroll, primary_button, text_button, text_input};
use crate::model::{ServerConfig, ServerGroup};
use eframe::egui;

pub enum GroupChoice {
    Cancel,
    Save,
    Ungroup,
}

pub fn edit(
    ctx: &egui::Context,
    draft: &mut ServerGroup,
    groups: &[ServerGroup],
    servers: &[ServerConfig],
) -> Option<GroupChoice> {
    let editing = groups.iter().any(|g| g.id == draft.id);
    let modal = egui::Modal::new(egui::Id::new("group_editor"))
        .frame(egui::Frame::NONE)
        .show(ctx, |ui| {
            crate::glass::modal()
                .show(ui, |ui| {
                    ui.set_width(340.0);
                    ui.heading(if editing { "Edit group" } else { "New group" });
                    ui.label("Group name");
                    text_input(
                        ui,
                        &mut draft.name,
                        "e.g. Admin",
                        ui.available_width() - 18.0,
                    );
                    ui.add_space(8.0);
                    member_list(ui, draft, groups, servers);
                    ui.add_space(6.0);
                    log_picker(ui, draft, servers);
                    ui.add_space(8.0);
                    let name = draft.name.trim();
                    let duplicate = groups
                        .iter()
                        .any(|g| g.id != draft.id && g.name.eq_ignore_ascii_case(name));
                    if duplicate {
                        ui.weak("Choose a different group name.");
                    }
                    let valid = !name.is_empty() && !draft.members.is_empty() && !duplicate;
                    footer(ui, editing, valid)
                })
                .inner
        });
    if modal.should_close() {
        Some(GroupChoice::Cancel)
    } else {
        modal.inner
    }
}

fn member_list(
    ui: &mut egui::Ui,
    draft: &mut ServerGroup,
    groups: &[ServerGroup],
    servers: &[ServerConfig],
) {
    ui.label("Projects to start together");
    modal_scroll(ui)
        .max_height((super::modal_body_max_height(ui) - 110.0).max(80.0))
        .show(ui, |ui| {
            for server in servers {
                let owner = groups
                    .iter()
                    .find(|group| group.id != draft.id && group.members.contains(&server.id));
                let mut selected = draft.members.contains(&server.id);
                let label = owner.map_or_else(
                    || server.name.clone(),
                    |g| format!("{} · {}", server.name, g.name),
                );
                let changed = ui
                    .push_id(&server.id, |ui| {
                        ui.add_enabled(owner.is_none(), egui::Checkbox::new(&mut selected, label))
                            .changed()
                    })
                    .inner;
                if changed {
                    if selected {
                        draft.members.insert(server.id.clone());
                    } else {
                        draft.remove_member(&server.id);
                    }
                }
            }
        });
}

fn log_picker(ui: &mut egui::Ui, draft: &mut ServerGroup, servers: &[ServerConfig]) {
    ui.horizontal(|ui| {
        ui.label("Log on start");
        let selected = servers
            .iter()
            .find(|s| Some(&s.id) == draft.open_log.as_ref());
        egui::ComboBox::from_id_salt("group_log")
            .selected_text(selected.map_or("Keep current", |s| s.name.as_str()))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut draft.open_log, None, "Keep current");
                for server in servers.iter().filter(|s| draft.members.contains(&s.id)) {
                    ui.selectable_value(&mut draft.open_log, Some(server.id.clone()), &server.name);
                }
            });
    });
}

fn footer(ui: &mut egui::Ui, editing: bool, valid: bool) -> Option<GroupChoice> {
    let mut choice = None;
    ui.horizontal(|ui| {
        if editing
            && ui
                .add(text_button("Ungroup"))
                .on_hover_text("Keep all projects and their running processes")
                .clicked()
        {
            choice = Some(GroupChoice::Ungroup);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add_enabled(valid, primary_button("Save")).clicked() {
                choice = Some(GroupChoice::Save);
            }
            if ui.add(text_button("Cancel")).clicked() {
                choice = Some(GroupChoice::Cancel);
            }
        });
    });
    choice
}
