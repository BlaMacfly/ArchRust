//! Combat côté moteur : attaque de la cible, coups et PV, animations, mort et résurrection au
//! village, objets au sol et ramassage, niveau. Protocole : `archrust_netclient::combat`.
//!
//! Commandes et touches :
//! * clic droit (sans glisser) sur un monstre : il devient la cible et le joueur l'attaque ; clic
//!   gauche sur la cible déjà choisie : attaque ; `F` : attaque la cible ; `/attaquer` (`/attack`) ;
//! * clic (gauche ou droit) sur un objet au sol, `Espace` (« Collect item » d'Archonia, DIK 57,
//!   `ItemAutoPickup`) pour l'objet le plus proche, `/ramasser` (`/loot`, `/pickup`) ;
//! * mort : fenêtre `UI_Resurrection` (« Ressusciter au village », confirmé par `UI_ResurrectTownConfirm` au-delà du
//!   niveau 5 hors guerre de siège, `FUN_1404f86a0`), ou `/ressusciter` (`/release`) sans confirmation ; orbe de
//!   résurrection : voir `app_consumables.rs`.
//!
//! Le serveur porte les coups : le client n'envoie qu'une demande d'attaque, et un déplacement
//! demandé par le joueur l'interrompt. Les animations suivent `charactertemplateanimation.ini`
//! (types 3 attaque, 4 coup reçu, 5 mort, voir `animation.rs`).

use super::App;
use crate::animation::{AnimType, Animator};
use crate::assets::Assets;
use crate::hud::HudState;
use crate::net::NetLink;
use crate::render::{DrawItem, Mesh};
use crate::scene::{box_mesh, build_clump_meshes, item_name_for_tid, patched_model_meshes, turn_towards};
use crate::ui::UiState;
use archrust_netclient::combat::{outcome, CombatCommand, GroundItem, ATTACKABLE_TYPE};

/// Bit « joueur » du type de personnage.
const TYPE_PC: u32 = 0x1;
use archrust_netclient::{Command, WorldEvent};
use archrust_protocol::schema::action_status;
use egui::{Align2, Color32, FontId, Pos2, Vec2};
use glam::{Mat4, Vec3};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::keyboard::KeyCode;

/// Distance de ramassage (le serveur accepte 2000 unités, depuis la destination de la marche).
const PICKUP_RANGE: f32 = 1800.0;
/// Délai avant de pouvoir redemander la résurrection ou le même ramassage.
const RETRY: Duration = Duration::from_secs(4);

/// Objet au sol et son modèle (`FIELD_DFF` de `ItemTemplateAll.ini`).
struct Loot {
    item: GroundItem,
    name: String,
    meshes: Vec<(Arc<Mesh>, Mat4)>,
    /// Hauteur du terrain sous l'objet (le serveur donne celle du monstre).
    ground_y: Option<f32>,
}

#[derive(Default)]
pub struct CombatGlue {
    /// Cible de l'attaque demandée au serveur.
    attacking: Option<i32>,
    /// Personnages qui ont frappé le joueur, et quand (priorité « m'attaque » de la touche Tab, `targeting.rs`).
    pub attacked_by: HashMap<i32, Instant>,
    pub player_dead: bool,
    /// Résurrection demandée (pas de nouvel envoi avant `RETRY`).
    resurrect_sent: Option<Instant>,
    /// Personnages morts (statut d'action 2), cadavres compris.
    dead: HashSet<i32>,
    /// Cadavres entrés dans la vue déjà morts : leur animateur prend la pose finale.
    corpses_in_view: HashSet<i32>,
    /// PV et maximum lus dans la vue d'un personnage, appliqués à l'entité une fois créée.
    view_stats: HashMap<i32, (Option<i32>, Option<i32>)>,
    ground: HashMap<i32, Loot>,
    /// Objet vers lequel le joueur marche pour le ramasser.
    pickup: Option<i32>,
    /// Ramassages envoyés, en attente de la réponse.
    requested: HashMap<i32, Instant>,
    /// Position du curseur à l'appui du bouton droit (un clic sans glisser attaque).
    right_press: Option<(f64, f64)>,
    /// Type de personnage par TID (`CharacterDataTable.txt`), lu au premier besoin.
    types: Option<HashMap<i32, u32>>,
    /// Modèles d'objet empilables (`IsStackable` d'`ItemTemplateAll.ini`), lus au premier ramassage.
    stackable: Option<HashSet<i32>>,
    /// Bouton « Wanted » de la fenêtre de mort : `Some(actif)` (voir `app_wanted.rs`), clic de la dernière image.
    pub wanted_button: Option<bool>,
    pub wanted_clicked: bool,
    /// « Revive in town » demande `UI_ResurrectTownConfirm` (`FUN_1404f86a0` : niveau > 5, hors guerre de siège de
    /// sa guilde), relevé à chaque image par `consumables_frame` (voir `app_consumables.rs`).
    pub town_confirm: bool,
    /// `UI_ResurrectTownConfirm` ouverte.
    confirm_town: bool,
    /// `levelupmessage.txt`, lu à la première montée de niveau.
    level_messages: Option<HashMap<(i32, i32), Vec<(String, egui::Color32)>>>,
}

/// Ce que la fenêtre egui dessine : textes projetés à l'écran (points egui).
#[derive(Default)]
pub struct CombatView {
    labels: Vec<(Pos2, String, Color32)>,
    dead: bool,
    can_resurrect: bool,
}

/// Type de modèle d'un TID (`CharacterType`), 0 s'il est inconnu.
/// Types de personnage par TID : colonne `Type` de `ini/CharacterDataTable.txt`, que charge Archonia
/// (`CharacterType` de `CharacterTemplatePublic.ini` vaut 0x30000 pour tous les modèles). 0x1 joueur,
/// 0x2 PNJ, 0x4 monstre, 0x8 créature d'ambiance, plus les bits de `ATTACKABLE_TYPE`.
fn character_types(assets: &Assets) -> HashMap<i32, u32> {
    let text = super::npc_glue::client_text_in(assets, "ini", "CharacterDataTable.txt");
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().unwrap_or_default().split('\t').map(str::trim).collect();
    let (Some(tid), Some(ty)) = (header.iter().position(|h| h.eq_ignore_ascii_case("TID")), header.iter().position(|h| h.eq_ignore_ascii_case("Type"))) else {
        return HashMap::new();
    };
    lines
        .filter_map(|l| {
            let cols: Vec<&str> = l.split('\t').collect();
            Some((cols.get(tid)?.trim().parse().ok()?, cols.get(ty)?.trim().parse::<i64>().ok()? as u32))
        })
        .collect()
}

/// Modèle posé au sol : `FIELD_DFF`, clump `f%07x.ecl`, sans repli sur le modèle porté.
fn field_model(assets: &Assets, tid: i32) -> Option<String> {
    let table = assets.table("ini", "ItemTemplateAll.ini").ok()?;
    field_model_in(&table, tid)
}

fn field_model_in(table: &archrust_data::ini::IniTable, tid: i32) -> Option<String> {
    let header = table.section("")?;
    let item = table.section(&tid.to_string())?;
    let col = header.entries.iter().find(|(_, v)| v.eq_ignore_ascii_case("FIELD_DFF"))?.0.as_str();
    let dff = item.get(col)?.trim().parse::<u32>().ok()?;
    (dff > 0).then(|| format!("f{dff:07x}.ecl"))
}

/// Maillages d'un modèle d'objet au sol (`character/<file>`). Certains (l'or, `f000010c.ecl`) portent
/// des couleurs de sommets pré-éclairées presque noires : elles sont ignorées, sinon l'objet serait
/// noir sous l'éclairage du moteur.
fn field_meshes(renderer: &mut crate::render::Renderer, assets: &Assets, file: &str) -> anyhow::Result<Vec<(Arc<Mesh>, Mat4)>> {
    if let Some(m) = patched_model_meshes(renderer, assets, &format!("character/{file}")) {
        return Ok(m);
    }
    let clump = assets.clump("character", file)?;
    let dark = |g: &archrust_data::rw::Geometry| {
        !g.colors.is_empty() && g.colors.iter().map(|c| c[0] as u32 + c[1] as u32 + c[2] as u32).sum::<u32>() / (g.colors.len() as u32 * 3) < 40
    };
    if !clump.geometries.iter().any(dark) {
        return Ok(build_clump_meshes(renderer, assets, &clump));
    }
    let mut lit = (*clump).clone();
    for g in lit.geometries.iter_mut().filter(|g| dark(g)) {
        g.colors.clear();
    }
    Ok(build_clump_meshes(renderer, assets, &Arc::new(lit)))
}

/// Libellé d'un objet au sol : nom de l'objet ; or : « %d %s » avec `Money_Name` (comme le prix des
/// fenêtres, FUN_1405d9cc0). Choix d'ArchRust : pas de nombre après le nom d'une pile.
fn loot_name(assets: &Assets, item: &GroundItem) -> String {
    if item.is_gold() {
        let text = super::npc_glue::client_text(assets, "uimessage.txt");
        let money = text.lines().filter_map(|l| l.split_once('\t')).find(|(k, _)| k.trim() == "Money_Name").map(|(_, v)| v.trim().to_string()).unwrap_or_default();
        return format!("{} {money}", item.count);
    }
    item_name_for_tid(assets, item.tid).unwrap_or_default()
}




#[cfg(test)]
mod level_tests {
    use super::*;

    #[test]
    fn messages_de_niveau_sans_les_retouches() {
        let t = parse_level_messages("Level\tTID\tColor1\tMessage1\tColor2\tMessage2\n1\t0\t1\tWelcome to Archonia!\t2\tYou can now collect your Lv1 level-up rewards from the event NPC\n4\t0\t16705056\tNiveau 4.\t16777215\tVoyez l'instructeur.\n40\t0\t1\tYou can now collect your Lv40 level-up rewards from the event NPC\t2\t\n4\t96\t1\tChevalier.\t2\t\n");
        assert_eq!(t[&(0, 4)], vec![("Niveau 4.".to_string(), egui::Color32::from_rgb(0xFE, 0xE6, 0x20)), ("Voyez l'instructeur.".to_string(), egui::Color32::WHITE)]);
        assert_eq!(t[&(96, 4)][0].0, "Chevalier.");
        assert!(!t.contains_key(&(0, 1)) && !t.contains_key(&(0, 40)));
    }

    /// Avec les données du client : l'événement existe, et aucune ligne ne cite Archonia.
    #[test]
    fn evenement_et_table_du_client() {
        let Some(dir) = std::env::var_os("ARCHRUST_GAME_DIR") else { return };
        let assets = crate::assets::Assets::new(Some(dir.into()), &[]);
        assert!(crate::app::portal_glue::ui_event_text(&assets, LEVEL_UP_EVENT).contains("Level Gained"));
        let t = parse_level_messages(&crate::app::npc_glue::client_text_in(&assets, "ini", "levelupmessage.txt"));
        assert!(t.contains_key(&(0, 2)) && t.values().flatten().all(|(l, _)| !l.contains("Archonia")));
    }
}

/// Événement de montée de niveau : « Level Gained!  You are now level {{…}} », `U_PC_LV.wav`.
/// Nom coréen (`레벨업`, EUC-KR) tel que le rend la table d'interface, octet par octet.
const LEVEL_UP_EVENT: &str = "\u{b7}\u{b9}\u{ba}\u{a7}\u{be}\u{f7}";

/// `levelupmessage.txt` (`Level`, `TID`, `Color1`, `Message1`, `Color2`, `Message2`, `FUN_140500770`) : (TID, 0 pour la
/// table commune ; niveau) → lignes. Les retouches d'Archonia sont écartées : la ligne du niveau 1 (« Welcome to
/// Archonia! ») et les récompenses de son PNJ d'événement (« level-up rewards »). `FUN_1404fa9e0` passe ces deux lignes à
/// `FUN_1405b8c70` : centre de l'écran, chacune dans sa couleur (`0xRRGGBB`, lecture déduite des valeurs du fichier).
fn parse_level_messages(text: &str) -> HashMap<(i32, i32), Vec<(String, egui::Color32)>> {
    let mut out = HashMap::new();
    for line in text.lines().skip(1) {
        let c: Vec<&str> = line.split('\t').collect();
        let Some(level) = c.first().and_then(|v| v.trim().parse::<i32>().ok()).filter(|l| (2..=120).contains(l)) else { continue };
        let tid = c.get(1).and_then(|v| v.trim().parse::<i32>().ok()).unwrap_or(0);
        let color = |i: usize| {
            let rgb = c.get(i).and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0xFF_FFFF);
            egui::Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
        };
        let lines: Vec<(String, egui::Color32)> = [(c.get(3), color(2)), (c.get(5), color(4))]
            .into_iter()
            .filter_map(|(m, col)| Some((m?.trim(), col)))
            .filter(|(m, _)| !m.is_empty() && !m.contains("Archonia") && !m.contains("level-up rewards"))
            .map(|(m, col)| (m.to_string(), col))
            .collect();
        if !lines.is_empty() {
            out.insert((tid, level), lines);
        }
    }
    out
}

impl App {
    fn combat_me(&self) -> i32 {
        self.player.as_ref().map_or(0, |p| p.cid)
    }

    fn combat_name(&self, cid: i32) -> String {
        self.player
            .as_ref()
            .filter(|p| p.cid == cid)
            .map(|p| p.name.clone())
            .or_else(|| self.entities.iter().find(|e| e.cid == cid).map(|e| e.name.clone()))
            .unwrap_or_else(|| format!("CID {cid}"))
    }

    fn combat_animator(&mut self, cid: i32) -> Option<&mut Animator> {
        if self.player.as_ref().is_some_and(|p| p.cid == cid) {
            return self.player_animator.as_mut().and_then(|(_, a)| a.as_mut());
        }
        self.animators.get_mut(&cid).and_then(|(_, a)| a.as_mut())
    }

    /// Vrai si le modèle porte les bits « attaquable » et « ciblable » et n'est pas un joueur (un
    /// joueur ne s'attaque qu'en combat de guildes, voir `guild.state.is_enemy`).
    /// Le modèle courant compte (monstre métamorphosé par une Mutation : type de la forme, `FUN_140170d10`).
    fn combat_attackable(&mut self, tid: i32) -> bool {
        let t = self.combat_char_type(tid);
        t & ATTACKABLE_TYPE == ATTACKABLE_TYPE && t & TYPE_PC == 0
    }

    /// Type de personnage du TID (`CharacterDataTable.txt`), 0 s'il est inconnu.
    pub(super) fn combat_char_type(&mut self, tid: i32) -> u32 {
        let assets = &self.assets;
        self.combat.types.get_or_insert_with(|| character_types(assets)).get(&tid).copied().unwrap_or(0)
    }

    /// Le personnage `cid` (modèle `tid`) peut-il être attaqué : monstre, joueur ennemi, ou invocation selon la règle
    /// de `app_summons.rs` (jamais la sienne). Jamais si le joueur ou la cible est métamorphosé en animal (`Type` & 8,
    /// voir `app_morph.rs`).
    fn combat_can_attack(&mut self, cid: i32, tid: Option<i32>) -> bool {
        if !self.morph_allows_attack(cid) {
            return false;
        }
        if let Some(ok) = self.summons_attackable(cid) {
            return ok;
        }
        tid.is_some_and(|t| self.combat_attackable(t)) || self.guild.state.is_enemy(cid) || self.pvp_target(cid)
    }

    /// Relevé des événements avant leur traitement par `on_world_event` (statuts de mort, vues,
    /// téléportation, objets retirés du sol).
    pub(super) fn combat_observe(&mut self, ev: &WorldEvent) {
        let me = self.combat_me();
        match ev {
            WorldEvent::Connected => self.combat_reset(),
            WorldEvent::Disconnected(_) => self.combat_reset(),
            WorldEvent::CharacterSeen(c) => {
                let s = c.stats.as_ref();
                self.combat.view_stats.insert(c.cid, (s.and_then(|s| s.hp), s.and_then(|s| s.max_hp)));
                if c.action_status == Some(action_status::DEAD) {
                    self.combat.dead.insert(c.cid);
                    self.combat.corpses_in_view.insert(c.cid);
                } else {
                    self.combat.dead.remove(&c.cid);
                }
            }
            WorldEvent::CharacterUpdated { cid, stats, action_status: status, .. } => {
                if *cid == me {
                    if let Some(s) = stats {
                        if s.exp.is_some() && s.exp != self.hud.stats.exp {
                            self.addons.fire("PLAYER_XP_UPDATE", "player");
                        }
                        if s.money.is_some() && s.money != self.hud.stats.money {
                            self.addons.fire_event("PLAYER_MONEY", &[]);
                        }
                    }
                }
                if let Some(status) = *status {
                    self.combat_status(*cid, status);
                }
            }
            WorldEvent::CharacterRemoved { cid, .. } if *cid != me => {
                self.combat.dead.remove(cid);
                self.combat.corpses_in_view.remove(cid);
                self.combat.view_stats.remove(cid);
                if self.combat.attacking == Some(*cid) {
                    self.combat.attacking = None;
                }
            }
            // Attaque refusée faute de flèches, de carreaux ou de PM (FUN_1404f84d0, FUN_1404f8540, FUN_1404f85b0) :
            // message d'Archonia, seulement pour le joueur ; le serveur a arrêté l'attaque.
            WorldEvent::CharacterAction { cid, result: Some(r @ (outcome::NOT_ENOUGH_ARROW | outcome::NOT_ENOUGH_BOLT | outcome::NOT_ENOUGH_MP)), .. } if *cid == me => {
                let key = match *r {
                    outcome::NOT_ENOUGH_ARROW => "CharacterAtkResultNotEnoughArrow",
                    outcome::NOT_ENOUGH_BOLT => "CharacterAtkResultNotEnoughBolt",
                    _ => "CharacterAtkResultNotEnoughMP",
                };
                let text = super::portal_glue::ui_event_text(&self.assets, key);
                self.hud.push_system(&text);
                self.combat_interrupt();
            }
            // Téléportation (résurrection au village) : la caméra suit le joueur.
            WorldEvent::CharacterMoved { cid, position, .. } if *cid == me => {
                if self.player.as_ref().is_some_and(|p| p.position.distance(*position) > 3000.0) {
                    self.camera.target = *position + Vec3::new(0.0, 100.0, 0.0);
                }
            }
            WorldEvent::ItemChanged(item) if item.operation == 1 => {
                if self.combat.ground.remove(&item.id).is_some() {
                    self.combat.requested.remove(&item.id);
                    if self.combat.pickup == Some(item.id) {
                        self.combat.pickup = None;
                    }
                    self.addons.fire("ARCHRUST_LOOT_REMOVED", item.id);
                }
            }
            _ => {}
        }
    }

    fn combat_reset(&mut self) {
        let types = std::mem::take(&mut self.combat.types);
        self.combat = CombatGlue { types, ..Default::default() };
    }

    /// Statut d'action reçu (AGPMCHARACTER op 1 champ 11) : mort ou retour à la vie.
    fn combat_status(&mut self, cid: i32, status: i8) {
        let me = self.combat_me();
        let dead = status == action_status::DEAD;
        if cid == me {
            if dead && !self.combat.player_dead {
                self.combat.player_dead = true;
                self.combat.attacking = None;
                self.combat.pickup = None;
                self.walking = false;
                if let Some(p) = self.player.as_mut() {
                    p.hp = Some(0);
                    p.destination = p.position;
                }
                self.hud.stats.hp = Some(0);
                self.addons.fire_event("PLAYER_DEAD", &[]);
            } else if !dead && self.combat.player_dead {
                self.combat.player_dead = false;
                self.combat.resurrect_sent = None;
                self.addons.fire_event("PLAYER_ALIVE", &[]);
                self.addons.fire_event("PLAYER_UNGHOST", &[]);
            }
            return;
        }
        if dead {
            if self.combat.dead.insert(cid) {
                log::debug!("{} ({cid}) vaincu", self.combat_name(cid));
                if self.combat.attacking == Some(cid) {
                    self.combat.attacking = None;
                    self.addons.fire_event("PLAYER_REGEN_ENABLED", &[]);
                }
            }
            if let Some(e) = self.entities.iter_mut().find(|e| e.cid == cid) {
                e.hp = Some(0);
                e.destination = e.position;
            }
        } else {
            self.combat.dead.remove(&cid);
            self.combat.corpses_in_view.remove(&cid);
        }
    }

    /// Coup reçu sur le canal 0x41 : PV, messages, chiffres et mentions (`app_boards.rs`), animations, AddOns.
    pub(super) fn on_combat_action(&mut self, ev: WorldEvent) {
        let WorldEvent::CharacterAction { cid, target_cid, result, factors, target_hp, damage, .. } = ev else {
            return;
        };
        let me = self.combat_me();
        let (by_me, on_me) = (cid == me, target_cid == me);
        if on_me && !by_me {
            self.combat.attacked_by.retain(|_, t| t.elapsed() < Duration::from_secs(60));
            self.combat.attacked_by.insert(cid, Instant::now());
        }
        let hp = factors.as_ref().and_then(|f| f.hp).or(target_hp);
        let previous = if on_me {
            self.player.as_ref().and_then(|p| p.hp).or(self.hud.stats.hp)
        } else {
            self.entities.iter().find(|e| e.cid == target_cid).and_then(|e| e.hp)
        };
        let damage = damage
            .filter(|d| *d > 0)
            .or_else(|| match (previous, hp) {
                (Some(a), Some(b)) if a > b => Some(a - b),
                _ => None,
            });
        if let Some(hp) = hp {
            if on_me {
                if let Some(p) = self.player.as_mut() {
                    p.hp = Some(hp);
                }
                self.hud.stats.hp = Some(hp);
            } else if let Some(e) = self.entities.iter_mut().find(|e| e.cid == target_cid) {
                e.hp = Some(hp);
            }
        }
        // L'attaquant se tourne vers sa cible et joue son attaque ; la cible touchée accuse le coup.
        // Comme Archonia, un monstre ou un autre personnage s'arrête au début de son coup : le
        // serveur n'envoie pas d'arrêt, et sans cela un monstre surpris en promenade poursuivrait sa
        // ronde à l'écran (et sa marche couperait l'animation d'attaque).
        if !by_me {
            if let Some(e) = self.entities.iter_mut().find(|e| e.cid == cid) {
                e.destination = e.position;
            }
        }
        let target_pos = if on_me {
            self.player.as_ref().map(|p| p.position)
        } else {
            self.entities.iter().find(|e| e.cid == target_cid).map(|e| e.position)
        };
        if let Some(to) = target_pos {
            let attacker = if by_me { self.player.as_mut() } else { self.entities.iter_mut().find(|e| e.cid == cid) };
            if let Some(a) = attacker {
                if let Some(turn) = turn_towards(a.position, to) {
                    a.turn_y = turn;
                }
            }
        }
        let assets = self.assets.clone();
        if let Some(a) = self.combat_animator(cid) {
            a.play_once(&assets, AnimType::Attack);
        }
        let touched = matches!(result, Some(outcome::SUCCESS | outcome::CRITICAL)) && damage.unwrap_or(0) > 0;
        if touched {
            if let Some(a) = self.combat_animator(target_cid) {
                a.play_once(&assets, AnimType::Hit);
            }
        }
        // Chiffres et mentions d'Archonia au-dessus de la cible (voir `app_boards.rs`).
        self.boards_on_hit(cid, target_cid, result, factors.as_ref(), damage);
        // Archonia n'écrit pas les coups dans la discussion : chiffres au-dessus de la cible seulement.
        // Riposte : sans cible, le joueur prend pour cible le monstre qui l'attaque.
        if on_me && self.addons.target_cid().is_none() && !self.combat.player_dead {
            self.addons.set_target(Some(cid));
        }
        if let Some(d) = damage {
            if touched {
                self.addons.combat(cid, target_cid, -(d as i64), hp.map(i64::from));
            }
        }
        log::debug!("action 0x41 : {} ({cid}) → {} ({target_cid}), résultat {result:?}, {damage:?} dégât(s), PV {hp:?}", self.combat_name(cid), self.combat_name(target_cid));
    }

    /// Objets au sol, résultats de ramassage, montées de niveau.
    pub(super) fn on_combat_event(&mut self, ev: WorldEvent) {
        let me = self.combat_me();
        match ev {
            WorldEvent::GroundItem(item) => {
                let name = loot_name(&self.assets, &item);
                let ground_y = self.terrain.height_at(item.position.x, item.position.z);
                let meshes = match self.gpu.as_mut() {
                    Some(gpu) => {
                        let model = field_model(&self.assets, item.tid);
                        let loaded = model.as_deref().and_then(|file| match field_meshes(&mut gpu.renderer, &self.assets, file) {
                            Ok(m) if !m.is_empty() => Some(m),
                            Ok(_) => None,
                            Err(e) => {
                                log::debug!("butin TID {} (modèle {file}) : {e:#}", item.tid);
                                None
                            }
                        });
                        loaded.unwrap_or_else(|| {
                            let color = if item.is_gold() { [1.0, 0.85, 0.2, 1.0] } else { [0.8, 0.8, 0.9, 1.0] };
                            vec![(Arc::new(box_mesh(&gpu.renderer, Vec3::splat(12.0), color)), Mat4::from_translation(Vec3::Y * 12.0))]
                        })
                    }
                    None => Vec::new(),
                };

                self.addons.fire("ARCHRUST_LOOT_SPAWNED", (item.iid, item.tid, item.count));
                self.combat.ground.insert(item.iid, Loot { item, name, meshes, ground_y });
            }
            WorldEvent::PickupResult { iid, success, tid, count } => {
                self.combat.requested.remove(&iid);
                let gold = tid == Some(archrust_netclient::combat::GOLD_TID);
                let name = self
                    .combat
                    .ground
                    .get(&iid)
                    .map(|l| l.name.clone())
                    .or_else(|| tid.and_then(|t| item_name_for_tid(&self.assets, t)))
                    .unwrap_or_else(|| "l'objet".into());
                // Ramassage (FUN_14053e1f0) : or → [EventMap] `Item_SuccessPickupMoney` ; objet → discussion SYSTEM
                // (FUN_1407a5fe0, voir `pickup_line`) ; refus → `Item_FailPickupItem` / …Money.
                if success && gold {
                    let n = count.unwrap_or(1);
                    let template = super::portal_glue::ui_event_text(&self.assets, "Item_SuccessPickupMoney");
                    let line = super::guild_glue::fill_braces(&template, &n.to_string());
                    self.hud.push_system(&line);
                    self.addons.fire_event_str("CHAT_MSG_MONEY", &[&line]);
                } else if success {
                    let line = self.pickup_line(iid, tid.unwrap_or(0), count.unwrap_or(1), name);
                    self.addons.fire_event_str("CHAT_MSG_LOOT", &[&line]);
                } else {
                    let text = super::portal_glue::ui_event_text(&self.assets, if gold { "Item_FailPickupMoney" } else { "Item_FailPickupItem" });
                    self.hud.push_system(&text);
                }
            }
            WorldEvent::LevelUp { cid } => {
                if cid == me {
                    let level = self.hud.stats.level.unwrap_or(0);
                    log::info!("niveau {level} atteint");
                    self.addons.fire("PLAYER_LEVEL_UP", level);
                    // FUN_1404fa9e0 : événement `레벨업` (« Level Gained! »), puis `levelupmessage.txt`.
                    let template = super::portal_glue::ui_event_text(&self.assets, LEVEL_UP_EVENT);
                    self.hud.push_system(&super::guild_glue::fill_braces(&template, &level.to_string()));
                    let assets = self.assets.clone();
                    let tid = self.player.as_ref().map_or(0, |p| p.tid);
                    let table = self.combat.level_messages.get_or_insert_with(|| parse_level_messages(&super::npc_glue::client_text(&assets, "levelupmessage.txt")));
                    let row = table.get(&(tid, level)).or_else(|| table.get(&(0, level))).cloned();
                    if let Some(lines) = row {
                        self.hud.show_center_message(lines);
                    }
                    self.audio.play_effect("sound/ui/U_PC_LV.wav");
                }
            }
            _ => {}
        }
    }

    /// Demande d'attaque de `cid` (clic, touche, commande).
    pub(super) fn combat_attack(&mut self, cid: i32) -> bool {
        if self.combat.player_dead {
            return false;
        }
        let Some((tid, name, hp)) = self.entities.iter().find(|e| e.cid == cid).map(|e| (e.tid, e.name.clone(), e.hp)) else {
            return false;
        };
        if self.combat.dead.contains(&cid) || hp == Some(0) {
            return false;
        }
        // Joueur de la guilde adverse, pendant un combat de guildes.
        if !self.combat_can_attack(cid, Some(tid)) {
            log::debug!("{name} ne peut pas être attaqué");
            return false;
        }
        let Some(net) = &self.net else { return false };
        // Attaque forcée (champ 6) : Ctrl enfoncé, comme Archonia (`FUN_1404e35d0`) ; nécessaire contre un joueur
        // qui n'est pas déjà un ennemi.
        let forced = self.addon_glue.modifiers.control_key();
        net.send(Command::Combat(CombatCommand::Attack { target: cid, forced }));
        self.addons.set_target(Some(cid));
        if self.combat.attacking != Some(cid) {
            log::debug!("attaque de {name}");
            if self.combat.attacking.is_none() {
                self.addons.fire_event("PLAYER_REGEN_DISABLED", &[]);
            }
        }
        self.combat.attacking = Some(cid);
        self.combat.pickup = None;
        self.buddy.follow = None;
        // Le serveur mène la marche jusqu'à la cible : pas de paquet d'arrêt du client, qui
        // interromprait l'attaque.
        self.walking = false;
        true
    }

    /// Le joueur attaque le personnage `cid`.
    pub(super) fn combat_is_attacking(&self, cid: i32) -> bool {
        self.combat.attacking == Some(cid)
    }

    /// Le joueur se déplace lui-même : l'attaque et le ramassage en cours sont abandonnés (le
    /// serveur arrête l'attaque au premier déplacement demandé).
    pub(super) fn combat_interrupt(&mut self) {
        if self.combat.attacking.take().is_some() {
            self.addons.fire_event("PLAYER_REGEN_ENABLED", &[]);
        }
        self.combat.pickup = None;
    }

    /// Ramassage d'un objet au sol : tout de suite s'il est à portée, sinon après la marche.
    pub(super) fn combat_pick_up(&mut self, iid: i32) -> bool {
        if self.combat.player_dead {
            return false;
        }
        let (Some(loot), Some(player)) = (self.combat.ground.get(&iid), self.player.as_ref()) else {
            return false;
        };
        let at = loot.item.position;
        let flat = |a: Vec3, b: Vec3| Vec3::new(a.x - b.x, 0.0, a.z - b.z).length();
        if flat(player.position, at) <= PICKUP_RANGE {
            self.combat_send_pickup(iid);
            return true;
        }
        let from = player.position;
        let dest = Vec3::new(at.x, Self::ground_height(&self.terrain, &self.objects, &self.assets, at.x, at.z).unwrap_or(at.y), at.z);
        if let Some(p) = self.player.as_mut() {
            p.destination = dest;
        }
        if let Some(net) = &self.net {
            net.send(Command::MoveTo { position: from, destination: dest });
        }
        self.combat.attacking = None;
        self.walking = true;
        self.combat.pickup = Some(iid);
        true
    }

    fn combat_send_pickup(&mut self, iid: i32) {
        if self.combat.requested.get(&iid).is_some_and(|t| t.elapsed() < RETRY) {
            return;
        }
        if let Some(net) = &self.net {
            net.send(Command::Combat(CombatCommand::PickUp(iid)));
            self.combat.requested.insert(iid, Instant::now());
        }
    }

    /// Monstre vivant et attaquable le plus proche (à 8000 unités au plus) dont le nom contient
    /// `wanted` (en minuscules ; vide = n'importe lequel).
    fn combat_nearest_prey(&mut self, wanted: &str) -> Option<i32> {
        let p = self.player.as_ref()?.position;
        let mut cands: Vec<(i32, i32, f32)> = self
            .entities
            .iter()
            .filter(|e| !e.is_player && e.hp != Some(0) && !self.combat.dead.contains(&e.cid))
            .filter(|e| wanted.is_empty() || e.name.to_lowercase().contains(wanted))
            .map(|e| (e.cid, e.tid, e.position.distance(p)))
            .filter(|(_, _, d)| *d <= 8000.0)
            .collect();
        cands.sort_by(|a, b| a.2.total_cmp(&b.2));
        cands.into_iter().find(|(_, tid, _)| self.combat_attackable(*tid)).map(|(cid, _, _)| cid)
    }

    /// Objet au sol le plus proche du joueur (pour `Espace` et `/ramasser`).
    fn combat_nearest_loot(&self) -> Option<i32> {
        let p = self.player.as_ref()?.position;
        self.combat
            .ground
            .values()
            .map(|l| (l.item.iid, Vec3::new(l.item.position.x - p.x, 0.0, l.item.position.z - p.z).length()))
            .filter(|(_, d)| *d <= 6000.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(iid, _)| iid)
    }

    /// Objet au sol sous le curseur (à moins de 30 px de sa projection).
    pub(super) fn combat_loot_under_cursor(&self) -> Option<i32> {
        let (Some(gpu), Some((cx, cy))) = (&self.gpu, self.last_cursor) else {
            return None;
        };
        let (w, h) = (gpu.renderer.config.width as f32, gpu.renderer.config.height as f32);
        let vp = self.camera.view_proj(gpu.renderer.aspect());
        self.combat
            .ground
            .values()
            .filter_map(|l| {
                let pos = Vec3::new(l.item.position.x, l.ground_y.unwrap_or(l.item.position.y) + 15.0, l.item.position.z);
                let c = vp * pos.extend(1.0);
                (c.w > 1e-3).then(|| {
                    let (sx, sy) = (((c.x / c.w) + 1.0) * 0.5 * w, (1.0 - c.y / c.w) * 0.5 * h);
                    (l.item.iid, ((sx - cx as f32).powi(2) + (sy - cy as f32).powi(2)).sqrt())
                })
            })
            .filter(|(_, d)| *d <= 30.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(iid, _)| iid)
    }

    /// Clic gauche en jeu, avant le déplacement : rend `true` s'il a été pris (mort, objet au sol,
    /// attaque de la cible déjà choisie).
    pub(super) fn combat_left_click(&mut self) -> bool {
        if self.combat.player_dead {
            return true;
        }
        if let Some(iid) = self.combat_loot_under_cursor() {
            return self.combat_pick_up(iid);
        }
        match self.entity_under_cursor() {
            Some(cid) if self.addons.target_cid() == Some(cid) => {
                // Objet de siège : carving du trône, catapulte, camp (voir `app_siege.rs`).
                if self.siege_click(cid) {
                    return true;
                }
                let tid = self.entities.iter().find(|e| e.cid == cid).map(|e| e.tid);
                if self.combat_can_attack(cid, tid) {
                    self.combat_attack(cid);
                    return true;
                }
                // PNJ déjà ciblé : lui parler (voir `app_npc.rs`).
                self.npc_talk(cid)
            }
            _ => false,
        }
    }

    /// Bouton droit : un clic sans glisser sur un monstre l'attaque, sur un objet le ramasse.
    pub(super) fn combat_right_button(&mut self, pressed: bool) {
        if pressed {
            self.combat.right_press = self.last_cursor;
            return;
        }
        let (Some(start), Some(now)) = (self.combat.right_press.take(), self.last_cursor) else {
            return;
        };
        if (start.0 - now.0).abs() > 5.0 || (start.1 - now.1).abs() > 5.0 || self.combat.player_dead {
            return;
        }
        if let Some(cid) = self.entity_under_cursor() {
            let tid = self.entities.iter().find(|e| e.cid == cid).map(|e| e.tid);
            if self.siege_click(cid) {
                return;
            }
            if self.combat_can_attack(cid, tid) {
                self.combat_attack(cid);
            } else if !self.npc_talk(cid) {
                // PNJ : dialogue (voir `app_npc.rs`) ; autre personnage : il devient la cible.
                self.addons.set_target(Some(cid));
            }
        } else if let Some(iid) = self.combat_loot_under_cursor() {
            self.combat_pick_up(iid);
        }
    }

    /// Touches du combat : `F` attaque la cible, `Espace` ramasse l'objet le plus proche.
    pub(super) fn combat_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::KeyF => {
                match self.addons.target_cid() {
                    Some(cid) => {
                        self.combat_attack(cid);
                    }
                    None => {}
                }
                true
            }
            KeyCode::Space => {
                match self.combat_nearest_loot() {
                    Some(iid) => {
                        self.combat_pick_up(iid);
                    }
                    None => {}
                }
                true
            }
            _ => false,
        }
    }

    /// `/attaquer`, `/ramasser`, `/ressusciter` (et alias anglais).
    pub(super) fn combat_slash(&mut self, cmd: &str, arg: &str) -> bool {
        match cmd {
            // `/attaquer` : la cible ; `/attaquer nom` (ou sans cible) : le monstre vivant le plus
            // proche dont le nom contient `nom`.
            "/attaquer" | "/attack" => {
                let wanted = arg.trim().to_lowercase();
                let pick = if wanted.is_empty() { self.addons.target_cid() } else { None };
                match pick.or_else(|| self.combat_nearest_prey(&wanted)) {
                    Some(cid) => {
                        self.combat_attack(cid);
                    }
                    None => self.ui.push_chat("[combat] Aucun monstre à attaquer à proximité."),
                }
            }
            "/ramasser" | "/loot" | "/pickup" => {
                self.combat_key(KeyCode::Space);
            }
            "/ressusciter" | "/release" | "/resurrect" => self.combat_resurrect(),
            _ => return false,
        }
        true
    }

    fn combat_resurrect(&mut self) {
        if !self.combat.player_dead {
            self.ui.push_chat("[combat] Vous n'êtes pas mort.");
            return;
        }
        if let Some(net) = &self.net {
            send_resurrect(net, &mut self.combat, &mut self.ui);
        }
    }

    /// Chaque image, avant la simulation : PV des vues, morts, marche vers un objet.
    pub(super) fn combat_frame(&mut self) {
        // PV et maximum de la vue, une fois l'entité créée par `on_world_event`.
        let pending: Vec<i32> = self.combat.view_stats.keys().copied().collect();
        for cid in pending {
            let Some(e) = self.entities.iter_mut().find(|e| e.cid == cid) else { continue };
            let (hp, max) = self.combat.view_stats.remove(&cid).unwrap_or_default();
            if e.hp.is_none() {
                e.hp = if self.combat.dead.contains(&cid) { Some(0) } else { hp };
            }
            if let Some(max) = max {
                self.hud.note_max_hp(cid, max);
            }
        }
        // Animations de mort (les animateurs sont recréés quand les maillages changent).
        let assets = self.assets.clone();
        let dead: Vec<i32> = self.combat.dead.iter().copied().collect();
        for cid in dead {
            let at_end = self.combat.corpses_in_view.contains(&cid);
            if let Some(a) = self.combat_animator(cid) {
                if !a.is_dead() {
                    a.set_dead(&assets, true, at_end);
                }
            }
        }
        let me = self.combat_me();
        let player_dead = self.combat.player_dead;
        if let Some(a) = self.combat_animator(me) {
            if a.is_dead() != player_dead {
                a.set_dead(&assets, player_dead, false);
            }
        }
        for (cid, (_, a)) in self.animators.iter_mut() {
            if let Some(a) = a.as_mut().filter(|a| a.is_dead() && !self.combat.dead.contains(cid)) {
                a.set_dead(&assets, false, false);
            }
        }
        // Marche vers un objet : ramassage dès qu'il est à portée.
        if let (Some(iid), Some(p)) = (self.combat.pickup, self.player.as_ref()) {
            match self.combat.ground.get(&iid) {
                Some(l) if Vec3::new(l.item.position.x - p.position.x, 0.0, l.item.position.z - p.position.z).length() <= PICKUP_RANGE => {
                    self.combat.pickup = None;
                    self.combat_send_pickup(iid);
                }
                Some(_) => {}
                None => self.combat.pickup = None,
            }
        }
        let now = Instant::now();
        self.combat.requested.retain(|_, t| now.duration_since(*t) < RETRY * 2);
        if let Some(cid) = self.combat.attacking {
            if !self.entities.iter().any(|e| e.cid == cid) {
                self.combat.attacking = None;
            }
        }
    }

    /// Modèles des objets au sol.
    pub(super) fn combat_draw_items(&self) -> Vec<DrawItem> {
        let mut out = Vec::new();
        for l in self.combat.ground.values() {
            let pos = Vec3::new(l.item.position.x, l.ground_y.unwrap_or(l.item.position.y), l.item.position.z);
            for (mesh, local) in &l.meshes {
                out.push(DrawItem { mesh: mesh.clone(), model: Mat4::from_translation(pos) * *local, tint: [1.0; 4], ambient: [0.0; 3], character: false });
            }
        }
        out
    }

    /// Textes à dessiner (avant l'emprunt du GPU par la fermeture egui).
    pub(super) fn combat_view(&self) -> CombatView {
        let mut view = CombatView {
            dead: self.combat.player_dead,
            can_resurrect: self.combat.resurrect_sent.is_none_or(|t| t.elapsed() >= RETRY),
            ..Default::default()
        };
        let Some(gpu) = &self.gpu else { return view };
        let ppp = gpu.window.scale_factor() as f32;
        let (w, h) = (gpu.renderer.config.width as f32 / ppp, gpu.renderer.config.height as f32 / ppp);
        let vp = self.camera.view_proj(gpu.renderer.aspect());
        let to_screen = |p: Vec3| {
            let c = vp * p.extend(1.0);
            (c.w > 1e-3 && c.z / c.w <= 1.0).then(|| Pos2::new(((c.x / c.w) + 1.0) * 0.5 * w, (1.0 - c.y / c.w) * 0.5 * h))
        };
        let me = self.combat_me();
        let player_pos = self.player.as_ref().map(|p| p.position);
        for l in self.combat.ground.values() {
            let pos = Vec3::new(l.item.position.x, l.ground_y.unwrap_or(l.item.position.y) + 45.0, l.item.position.z);
            if player_pos.is_some_and(|pp| pp.distance(pos) > 8000.0) {
                continue;
            }
            if let Some(p) = to_screen(pos) {
                let mine = l.item.owner_cid.is_none_or(|o| o == me);
                let color = match (l.item.is_gold(), mine) {
                    (_, false) => Color32::from_rgb(150, 150, 150),
                    (true, true) => Color32::from_rgb(255, 210, 60),
                    (false, true) => Color32::from_rgb(235, 235, 235),
                };
                view.labels.push((p, l.name.clone(), color));
            }
        }
        view
    }
}

fn send_resurrect(net: &NetLink, glue: &mut CombatGlue, _ui: &mut UiState) {
    if glue.resurrect_sent.is_some_and(|t| t.elapsed() < RETRY) {
        return;
    }
    net.send(Command::Combat(CombatCommand::ResurrectTown));
    glue.resurrect_sent = Some(Instant::now());
    log::info!("résurrection au village demandée");
}

/// Dessin egui : noms des objets au sol, fenêtre de résurrection. Fonction libre :
/// appelée dans la fermeture egui, qui n'emprunte que certains champs de l'application.
pub fn panel(
    ctx: &egui::Context,
    glue: &mut CombatGlue,
    view: &CombatView,
    hud: &mut HudState,
    assets: &Assets,
    net: Option<&NetLink>,
    ui: &mut UiState,
) {
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::new("archrust-combat")));
    for (pos, text, color) in &view.labels {
        let font = FontId::proportional(12.0);
        painter.text(*pos + Vec2::splat(1.0), Align2::CENTER_BOTTOM, text, font.clone(), Color32::from_black_alpha(200));
        painter.text(*pos, Align2::CENTER_BOTTOM, text, font, *color);
    }
    if view.dead {
        let (town, wanted) = crate::hud::draw_resurrection_with(ctx, hud, assets, view.can_resurrect, glue.wanted_button);
        glue.wanted_clicked |= wanted;
        // `CharCheckResurrectionToTown` : confirmation au-delà du niveau 5, sinon envoi direct (op 9).
        let confirmed = match town {
            true if glue.town_confirm => {
                glue.confirm_town = true;
                false
            }
            _ if glue.confirm_town => match crate::hud::draw_resurrect_town_confirm(ctx, hud, assets) {
                Some(answer) => {
                    glue.confirm_town = false;
                    answer
                }
                None => false,
            },
            town => town,
        };
        if confirmed {
            match net {
                Some(net) => send_resurrect(net, glue, ui),
                None => log::info!("résurrection : hors ligne"),
            }
        }
    } else {
        glue.confirm_town = false;
    }
}

/// Modèles empilables d'`ItemTemplateAll.ini` (colonne `IsStackable`).
fn stackable_tids(assets: &Assets) -> HashSet<i32> {
    let Ok(table) = assets.table("ini", "ItemTemplateAll.ini") else { return HashSet::new() };
    let Some(column) = table.section("").and_then(|h| h.entries.iter().find(|(_, v)| v.eq_ignore_ascii_case("IsStackable")).map(|(k, _)| k.clone())) else {
        return HashSet::new();
    };
    table
        .sections
        .iter()
        .filter(|s| s.get(&column).and_then(|v| v.trim().parse::<f64>().ok()).is_some_and(|v| v != 0.0))
        .filter_map(|s| s.name.parse().ok())
        .collect()
}

/// Morceaux de « Gained … » (FUN_1407a5fe0) : objet empilable `Gained <nom> <n> Item(s)` (sysstr 350) ; sinon
/// `Gained <C couleur><ITEM::IID::nom + N [a/b]><C blanc> Item` (sysstr 351), nom coloré et lié.
fn pickup_parts(name: &str, color: Option<u32>, iid: i32, count: i32, stackable: bool, words: (&str, &str)) -> Vec<(String, Option<u32>)> {
    if stackable {
        vec![(format!("Gained {name} {count} {}", words.0), None)]
    } else {
        vec![("Gained ".into(), None), (crate::chat_links::item_link(iid, name), color), (format!(" {}", words.1), None)]
    }
}

impl App {
    /// Objet ramassé (FUN_1407a5fe0) : ligne SYSTEM de la discussion, objet lié (`chat_links`) sauf s'il s'empile.
    /// Nom et couleur : première ligne de son infobulle (renforcement et sockets compris), sinon nom du modèle. Écart :
    /// la couleur suit l'infobulle d'ArchRust (`ITEM_TOOLTIP_COLOR_*`), pas les rangs de FUN_1407a5fe0. Rend le texte
    /// sans balises, pour les AddOns.
    fn pickup_line(&mut self, iid: i32, tid: i32, count: i32, fallback: String) -> String {
        let assets = self.assets.clone();
        let stackable = self.combat.stackable.get_or_insert_with(|| stackable_tids(&assets)).contains(&tid);
        let first = self.items.get(&iid).cloned().and_then(|item| self.item_tooltip_lines(&item).into_iter().next());
        let (name, color) = match first {
            Some((n, c)) if !n.is_empty() => (n, Some(u32::from_be_bytes([0, c.r(), c.g(), c.b()]))),
            _ => (item_name_for_tid(&assets, tid).unwrap_or(fallback), None),
        };
        let words = (super::npc_glue::sysstr(&assets, 350).unwrap_or_else(|| "Item(s)".into()), super::npc_glue::sysstr(&assets, 351).unwrap_or_else(|| "Item".into()));
        let parts = pickup_parts(&name, color, iid, count, stackable, (&words.0, &words.1));
        let refs: Vec<(&str, Option<u32>)> = parts.iter().map(|(t, c)| (t.as_str(), *c)).collect();
        self.push_system_chat(&refs);
        crate::chat_links::display(&parts.iter().map(|(t, _)| t.as_str()).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn message_de_ramassage() {
        let p = super::pickup_parts("Épée courte + 5 [2/3]", Some(0xFF_D700), 77, 1, false, ("Item(s)", "Item"));
        let text: String = p.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(text, "Gained <ITEM::77::Épée courte + 5 [2/3]> Item");
        assert_eq!(p[1].1, Some(0xFF_D700), "nom coloré");
        assert_eq!(crate::chat_links::split(&text)[1].iid, Some(77));
        let p = super::pickup_parts("Small Life Potion", None, 78, 3, true, ("Item(s)", "Item"));
        assert_eq!(p, vec![("Gained Small Life Potion 3 Item(s)".to_string(), None)]);
    }

    use super::*;

    #[test]
    fn modele_au_sol_sans_repli_base() {
        let table = archrust_data::ini::IniTable::parse("0=BASE_DFF\n7=field_dff\n[123]\n0=999\n7=118\n[124]\n0=118\n7=0\n[125]\n0=118\n[126]\n0=118\n7=invalide\n[127]\n0=118\n7=-1\n");
        assert_eq!(field_model_in(&table, 123).as_deref(), Some("f0000076.ecl"));
        for tid in [124, 125, 126, 127, 999] {
            assert_eq!(field_model_in(&table, tid), None, "TID {tid}");
        }
        let sans_colonne = archrust_data::ini::IniTable::parse("0=BASE_DFF\n[123]\n0=118\n");
        assert_eq!(field_model_in(&sans_colonne, 123), None);
    }

    #[test]
    fn modele_au_sol_donnees_game() {
        let Some(dir) = std::env::var_os("ARCHRUST_GAME_DIR") else { return };
        let assets = Assets::new(Some(dir.into()), &[]);
        assert_eq!(field_model(&assets, 123).as_deref(), Some("f0000076.ecl"));
        for file in ["f0000076.ecl", "f000002e.ecl", "f000010c.ecl"] {
            let clump = assets.clump("character", file).expect("modèle F du client");
            assert_eq!(clump.atomics.len(), 1, "{file}");
            eprintln!("butin : {file}, {} atomic(s), {} géométrie(s)", clump.atomics.len(), clump.geometries.len());
        }
        let porte = assets.clump("character", "d0000076.ecl").expect("modèle porté témoin");
        assert_eq!(porte.atomics.len(), 8);
        eprintln!("témoin porté : d0000076.ecl, {} atomics ; TID 123 sélectionne F", porte.atomics.len());
    }


    /// Avec les données du client (`ARCHRUST_GAME_DIR`) : un PNJ (Quig, 426) ne s'attaque pas, un
    /// monstre (Green Worm, 450) si, un joueur (Archer, 1) seulement en combat de guildes.
    #[test]
    fn types_de_personnage_d_archonia() {
        let Some(dir) = std::env::var_os("ARCHRUST_GAME_DIR") else { return };
        let types = character_types(&Assets::new(Some(dir.into()), &[]));
        assert_eq!(types.get(&426), Some(&0x2));
        assert_eq!(types.get(&450), Some(&0x30004));
        assert_eq!(types.get(&1), Some(&0x30001));
    }
}
