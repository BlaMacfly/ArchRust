//! Macros de compétences d'Archonia (AgcmUISkillMacro, ajout d'Archonia gardé), d'après `UI_1024X768.ini` :
//!
//! * `UI_SkillMacro` (869 × 652, `macros_bg.png`) : onglet `TabSwitch` (commutateur d'équipement), profil
//!   `CmbProfile` (+ flèche `CmbProfileArrow`, 5 profils), nom du profil `EditProfileName` et `BtnRenameProfile`,
//!   macros `LstRow0…10` (`row_bg.png`, `SkillMacro_SelectConfig`), nom `EditName`, raccourci `LblHotkeyValue` et
//!   `BtnSetHotkey` (« REC »), `BtnRecordKeys` (« REC KEYS »), mode `CmbMode` (Toggle / Hold), `BtnSave` /
//!   `BtnDelete`, case `ChkForcePvP` et son libellé, grille `UI_SkillMacro_Grid` (3 × 10 cases de 50 × 49, écarts
//!   9 et 44, `SkillMacro_AddSlot` / `SlotRightClick`) avec ses numéros `LblSlotNum0…29` et ses touches
//!   `KeyIcon0…29`, `BtnStart` (« Clear Keys »), `BtnStop` (« Reset »), `BtnAdd` / `BtnRemove`, fermeture.
//! * `UI_MacroMiniBtn` (40 × 40, `macro_mini_icon_*.png`, « Macro Manager ») : ouvre ou ferme `UI_SkillMacro`.
//!
//! Les demandes reviennent au moteur en [`MacroUi`] (voir `app_skillmacro.rs`).

use super::items_ui::icon as item_icon;
use super::npc_ui::{frame, window};
use super::options_ui::checkbox;
use super::portal_ui::{control_text, state_button, static_text};
use super::skills_ui::{skill_icon, SkillDrag, SlotDrag};
use super::*;

/// Fenêtres chargées avec le HUD.
pub(super) const SKILLMACRO_WINDOWS: [&str; 2] = ["UI_SkillMacro", "UI_MacroMiniBtn"];

/// Cases de la grille (`KeyIcon0…29`).
pub const MACRO_CELLS: usize = 30;
/// Lignes de la liste des macros (`LstRow0…10`).
pub const MACRO_ROWS: usize = 11;

/// Contenu d'une case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacroCell {
    Skill(i32),
    Item { tid: i32, count: i32 },
    /// Touche enregistrée (« REC KEYS ») : libellé et texture `<t|s|c|a><touche>icon.png` (`KeyIcon<n>`).
    Key { label: String, icon: Option<String> },
}

/// Case de la grille saisie à la souris.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CellDrag {
    pos: usize,
}

pub struct MacroView<'a> {
    pub profiles: &'a [String],
    pub profile: usize,
    pub profile_edit: &'a mut String,
    /// Nom des macros (vide : ligne libre).
    pub configs: [&'a str; MACRO_ROWS],
    pub selected: Option<usize>,
    /// Macro en cours d'exécution.
    pub running: Option<usize>,
    pub name_edit: &'a mut String,
    pub hotkey: &'a str,
    /// Libellés des modes et mode choisi.
    pub modes: &'a [String],
    pub mode: usize,
    pub force_pvp: bool,
    pub cells: &'a [Option<MacroCell>],
    /// Enregistrement des touches (« REC KEYS ») en cours.
    pub recording_keys: bool,
}

/// Demandes de `UI_SkillMacro`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacroUi {
    Close,
    /// Onglet « Switch » (`SwitchEditor_SwapToSwitch`).
    Switch,
    SelectProfile(usize),
    Rename,
    SelectConfig(usize),
    SetHotkey,
    RecordKeys,
    Mode(usize),
    Save,
    Delete,
    Add,
    ForcePvP,
    /// « Clear Keys » (`SkillMacro_Start`).
    ClearKeys,
    /// « Reset » (`SkillMacro_Stop`).
    Reset,
    /// Compétence lâchée sur une case.
    DropSkill { pos: usize, tid: i32 },
    /// Objet lâché sur une case (contrôlé par le moteur : consommables seulement).
    DropItem { pos: usize, iid: i32, tid: i32 },
    /// Case de la barre rapide lâchée sur une case.
    DropSlot { pos: usize, slot: usize },
    Move { from: usize, to: usize },
    Remove(usize),
}

fn edit(ui: &mut egui::Ui, r: Rect, id: &str, text: &mut String, font: f32) {
    let e = egui::TextEdit::singleline(text)
        .id(egui::Id::new(("archonia-skillmacro-edit", id)))
        .frame(false)
        .char_limit(31)
        .font(FontId::proportional(font))
        .text_color(Color32::WHITE);
    ui.put(r.shrink2(Vec2::new(4.0, 2.0)), e);
}

/// Liste déroulante (`OP_Combo_a/b.png`) et sa flèche : rend le choix fait.
#[allow(clippy::too_many_arguments)]
fn combo(ctx: &egui::Context, ui: &mut egui::Ui, hud: &mut HudState, assets: &Assets, painter: &egui::Painter, r: Rect, c: &UiControl, arrow: Option<(&UiControl, Rect)>, choices: &[String], chosen: usize, font: f32) -> Option<usize> {
    let resp = ui.interact(r, egui::Id::new(("skillmacro-combo", &c.name)), egui::Sense::click());
    let tex = if resp.hovered() { c.textures.get(1).or(c.textures.first()) } else { c.textures.first() };
    if let Some((_, t)) = tex.cloned() {
        control_image(ctx, hud, assets, painter, r, c.size, &t, 1.0);
    }
    let popup = egui::Id::new(("skillmacro-combo-open", &c.name));
    let mut open = ui.data(|d| d.get_temp::<bool>(popup)).unwrap_or(false);
    if resp.clicked() {
        open = !open;
    }
    if let Some((ac, ar)) = arrow {
        if state_button(ctx, ui, hud, assets, painter, ar, ac, "", font, true, ("skillmacro-combo-arrow", &c.name)).clicked() {
            open = !open;
        }
    }
    if let Some(t) = choices.get(chosen) {
        let tr = Rect::from_min_max(r.min, Pos2::new(arrow.map_or(r.max.x, |(_, ar)| ar.min.x), r.max.y));
        control_text(painter, tr, c, t, font, None);
    }
    let mut picked = None;
    if open {
        let row_h = r.height();
        let list = Rect::from_min_size(r.left_bottom(), Vec2::new(r.width(), row_h * choices.len() as f32));
        let fg = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new(("skillmacro-combo-list", &c.name))));
        fg.rect_filled(list, 2.0, Color32::from_black_alpha(230));
        for (i, t) in choices.iter().enumerate() {
            let rr = Rect::from_min_size(list.min + Vec2::new(0.0, row_h * i as f32), Vec2::new(r.width(), row_h));
            let item = ui.interact(rr, egui::Id::new(("skillmacro-combo-item", &c.name, i)), egui::Sense::click());
            if item.hovered() || i == chosen {
                fg.rect_filled(rr, 0.0, Color32::from_rgb(90, 70, 40));
            }
            shadow_text(&fg, rr.left_center() + Vec2::new(6.0, 0.0), Align2::LEFT_CENTER, t, font, Color32::WHITE);
            if item.clicked() {
                picked = Some(i);
                open = false;
            }
        }
    }
    ui.data_mut(|d| d.insert_temp(popup, open));
    picked
}

/// Objet lâché sur `resp`, seulement s'il est du type `T` : `dnd_release_payload` d'egui 0.31 retire la charge
/// même quand le type ne correspond pas (elle serait perdue pour l'essai suivant).
fn released<T: std::any::Any + Send + Sync>(ctx: &egui::Context, resp: &egui::Response) -> Option<std::sync::Arc<T>> {
    if egui::DragAndDrop::has_payload_of_type::<T>(ctx) {
        resp.dnd_release_payload::<T>()
    } else {
        None
    }
}

/// Bouton `UI_MacroMiniBtn` : `true` si cliqué.
pub fn draw_macro_mini_button(ctx: &egui::Context, hud: &mut HudState, assets: &Assets) -> bool {
    super::draw_boss_button(ctx, hud, assets, "UI_MacroMiniBtn")
}

/// Fenêtre des macros.
pub fn draw_skill_macro(ctx: &egui::Context, hud: &mut HudState, assets: &Assets, view: MacroView, out: &mut Vec<MacroUi>) {
    let Some(w) = window(hud, assets, "UI_SkillMacro") else { return };
    let MacroView { profiles, profile, profile_edit, configs, selected, running, name_edit, hotkey, modes, mode, force_pvp, cells, recording_keys } = view;
    frame(ctx, hud, assets, &w, "archonia-skill-macro", |ui, hud, layout, origin, painter| {
        let s = layout.scale;
        let font = (11.0 * s).max(9.0);
        let cell_drag = egui::DragAndDrop::payload::<CellDrag>(ctx).map(|d| *d);
        let dragging = cell_drag.is_some()
            || egui::DragAndDrop::has_payload_of_type::<ItemDrag>(ctx)
            || egui::DragAndDrop::has_payload_of_type::<SkillDrag>(ctx)
            || egui::DragAndDrop::has_payload_of_type::<SlotDrag>(ctx);
        // Flèche d'une liste déroulante : contrôle suivant, placé relativement à elle (`CtrlParent`).
        let arrow_of = |combo: &UiControl, arrow: &str| -> Option<(UiControl, Rect)> {
            let a = w.control(arrow)?.clone();
            let pos = if a.pos[0] < combo.pos[0] { [combo.pos[0] + a.pos[0], combo.pos[1] + a.pos[1]] } else { a.pos };
            let r = layout.rect(origin, pos, a.size);
            Some((a, r))
        };
        for c in &w.controls {
            let r = layout.rect(origin, c.pos, c.size);
            let name = c.name.strip_prefix("UI_SkillMacro_").unwrap_or(&c.name);
            if let Some(k) = name.strip_prefix("LstRow").and_then(|n| n.parse::<usize>().ok()) {
                let label = configs.get(k).copied().unwrap_or("");
                if label.is_empty() {
                    continue;
                }
                if selected == Some(k) {
                    if let Some((_, t)) = c.textures.first() {
                        control_image(ctx, hud, assets, painter, r, c.size, t, 1.0);
                    }
                }
                if state_button(ctx, ui, hud, assets, painter, r, c, "", font, true, ("skillmacro-row", k)).clicked() {
                    out.push(MacroUi::SelectConfig(k));
                }
                let color = (running == Some(k)).then_some(Color32::from_rgb(120, 255, 140));
                control_text(painter, r, c, label, font, color);
                continue;
            }
            // Numéros et touches des cases : dessinés avec la grille.
            if name.starts_with("LblSlotNum") {
                control_text(painter, r, c, static_text(c).trim(), font * 0.9, Some(Color32::from_rgb(200, 190, 160)));
                continue;
            }
            if name.starts_with("KeyIcon") {
                continue;
            }
            match (c.kind, name) {
                (8, "Grid") => {
                    let [gx, gy, cw, ch] = c.grid.unwrap_or([9.0, 44.0, 50.0, 49.0]);
                    for pos in 0..MACRO_CELLS {
                        let (row, col) = (pos / 10, pos % 10);
                        let cell = layout.rect(origin, [c.pos[0] + col as f32 * (cw + gx), c.pos[1] + row as f32 * (ch + gy)], [cw, ch]);
                        if let Some((_, t)) = c.textures.first() {
                            control_image(ctx, hud, assets, painter, cell, [cw, ch], t, 1.0);
                        }
                        let resp = ui.interact(cell, egui::Id::new(("skillmacro-cell", pos)), egui::Sense::click_and_drag());
                        if let Some(content) = cells.get(pos).and_then(|c| c.as_ref()) {
                            let lifted = cell_drag.is_some_and(|d| d.pos == pos);
                            let tint = if lifted { Color32::from_white_alpha(70) } else { Color32::WHITE };
                            match content {
                                MacroCell::Skill(tid) => skill_icon(ctx, hud, assets, painter, cell, *tid, tint),
                                MacroCell::Item { tid, count } => {
                                    item_icon(ctx, hud, assets, painter, cell, Some(*tid), tint);
                                    if *count > 1 {
                                        shadow_text(painter, cell.right_bottom() - Vec2::new(3.0, 2.0) * s, Align2::RIGHT_BOTTOM, &count.to_string(), font, Color32::WHITE);
                                    }
                                }
                                MacroCell::Key { label, icon } => match icon.as_deref().and_then(|n| hud.image(ctx, assets, n)) {
                                    Some((tex, _)) => {
                                        painter.image(tex, cell.shrink(1.0), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), tint);
                                    }
                                    None => {
                                    painter.rect_filled(cell.shrink(3.0 * s), 3.0, Color32::from_rgba_unmultiplied(30, 40, 60, 220));
                                    painter.rect_stroke(cell.shrink(3.0 * s), 3.0, egui::Stroke::new(1.0_f32, Color32::from_rgb(160, 150, 120)), egui::StrokeKind::Inside);
                                    shadow_text(painter, cell.center(), Align2::CENTER_CENTER, label, font, Color32::WHITE);
                                    }
                                },
                            }
                            if resp.dragged() {
                                resp.dnd_set_drag_payload(CellDrag { pos });
                            }
                            // `SkillMacro SlotClick` / `SlotRightClick` (`FUN_1406661d0`) : clic gauche ou droit, case vidée.
                            if resp.clicked() || resp.secondary_clicked() {
                                out.push(MacroUi::Remove(pos));
                            }
                        }
                        if let Some(d) = released::<CellDrag>(ctx, &resp) {
                            if d.pos != pos {
                                out.push(MacroUi::Move { from: d.pos, to: pos });
                            }
                        } else if let Some(d) = released::<SkillDrag>(ctx, &resp) {
                            out.push(MacroUi::DropSkill { pos, tid: d.tid });
                        } else if let Some(d) = released::<ItemDrag>(ctx, &resp) {
                            if !d.bank {
                                out.push(MacroUi::DropItem { pos, iid: d.iid, tid: d.tid });
                            }
                        } else if let Some(d) = released::<SlotDrag>(ctx, &resp) {
                            out.push(MacroUi::DropSlot { pos, slot: d.slot });
                        }
                        let target = dragging && resp.contains_pointer();
                        if resp.hovered() || target {
                            let color = if target { Color32::from_rgb(255, 210, 110) } else { Color32::from_rgb(120, 200, 255) };
                            painter.rect_stroke(cell, 2.0, egui::Stroke::new(1.0_f32, color), egui::StrokeKind::Inside);
                        }
                    }
                }
                // Onglets sans texture ni texte : dessinés dans `macros_bg.png`.
                (3, "TabSwitch") => {
                    let resp = ui.interact(r, egui::Id::new("skillmacro-tab-switch"), egui::Sense::click());
                    if resp.hovered() {
                        painter.rect_filled(r, 2.0, Color32::from_white_alpha(12));
                    }
                    if resp.clicked() {
                        out.push(MacroUi::Switch);
                    }
                }
                (5, "CmbProfile") => {
                    let arrow = arrow_of(c, "UI_SkillMacro_CmbProfileArrow");
                    if let Some(i) = combo(ctx, ui, hud, assets, painter, r, c, arrow.as_ref().map(|(a, r)| (a, *r)), profiles, profile, font) {
                        out.push(MacroUi::SelectProfile(i));
                    }
                }
                (5, "CmbMode") => {
                    let arrow = arrow_of(c, "UI_SkillMacro_CmbModeArrow");
                    if let Some(i) = combo(ctx, ui, hud, assets, painter, r, c, arrow.as_ref().map(|(a, r)| (a, *r)), modes, mode, font) {
                        out.push(MacroUi::Mode(i));
                    }
                }
                (3, "CmbProfileArrow" | "CmbModeArrow") => {}
                (2, "EditProfileName" | "EditName") => {
                    if let Some((_, t)) = c.textures.first() {
                        control_image(ctx, hud, assets, painter, r, c.size, t, 1.0);
                    }
                    if name == "EditName" {
                        edit(ui, r, name, name_edit, font);
                    } else {
                        edit(ui, r, name, profile_edit, font);
                    }
                }
                (3, "ChkForcePvP") => {
                    if checkbox(ctx, ui, hud, assets, painter, r, c, force_pvp, true, "skillmacro-force-pvp").clicked() {
                        out.push(MacroUi::ForcePvP);
                    }
                }
                (1, "LblForcePvP") => {
                    // Libellé à droite de la case (le contrôle commence sous elle).
                    let lr = Rect::from_min_max(Pos2::new(r.min.x + 24.0 * s, r.min.y), r.max);
                    control_text(painter, lr, c, static_text(c).trim(), font, None);
                }
                (1, "LblHotkeyValue") => control_text(painter, r, c, hotkey, font, None),
                // Titre et « SAVED MACROS » : dessinés dans `macros_bg.png` (textes vides dans l'ini).
                (1, "LblTitle" | "LblSavedMacros") => {}
                (1, _) => control_text(painter, r, c, static_text(c).trim(), font, None),
                (3, _) => {
                    let action = match name {
                        "BtnClose" => MacroUi::Close,
                        "BtnRenameProfile" => MacroUi::Rename,
                        "BtnSetHotkey" => MacroUi::SetHotkey,
                        "BtnRecordKeys" => MacroUi::RecordKeys,
                        "BtnSave" => MacroUi::Save,
                        "BtnDelete" | "BtnRemove" => MacroUi::Delete,
                        "BtnAdd" => MacroUi::Add,
                        "BtnStart" => MacroUi::ClearKeys,
                        "BtnStop" => MacroUi::Reset,
                        _ => continue,
                    };
                    let needs_config = matches!(action, MacroUi::SetHotkey | MacroUi::RecordKeys | MacroUi::Save | MacroUi::Delete | MacroUi::ClearKeys | MacroUi::Reset);
                    let enabled = !needs_config || selected.is_some();
                    let label = if action == MacroUi::RecordKeys && recording_keys { "STOP" } else { static_text(c) };
                    if state_button(ctx, ui, hud, assets, painter, r, c, label, font, enabled, ("skillmacro-btn", name)).clicked() {
                        out.push(action);
                    }
                }
                _ => {}
            }
        }
    });
}
