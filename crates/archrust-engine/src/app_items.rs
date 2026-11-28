//! Objets côté moteur : inventaire actif et équipement. Protocole : `archrust_netclient::items`.
//!
//! Souris (fenêtres d'Archonia, voir `hud_items.rs`) :
//! * clic droit sur un objet du sac : le porter (`Type` 0 d'`ItemTemplateAll.ini`) ou l'utiliser
//!   (potion, parchemin) ; clic droit sur un objet porté : le ranger ;
//! * glisser dans le sac : déplacer (sur une pile du même objet : les réunir) ; glisser vers un
//!   emplacement de la fenêtre du personnage : porter ; glisser un objet porté vers le sac : le
//!   ranger à cette place ; lâcher un objet du sac hors des fenêtres : le détruire (après accord) ;
//! * Maj + clic sur une pile : la séparer (quantité choisie, case libre trouvée par le client) ;
//! * Ctrl + clic, saisie de discussion ouverte : lien de l'objet dans la saisie (voir `chat_links`).
//!
//! Touches et commandes : `C` fenêtre du personnage (`/perso`) ; `/utiliser nom` (`/use`),
//! `/porter nom` (`/equip`), `/ranger nom` (`/unequip`), `/detruire nom` (`/destroy`),
//! `/retour` (`/return`) après un parchemin aller-retour, `/jeteror [montant]` (`/dropgold`).
//!
//! Or jeté (`UI_DropMoneyFromInventory`) : clic sur l'or de l'inventaire (l'ouverture `INV_OpenDropMoney` est
//! débranchée dans Archonia) ; « Confirm » (`Inventory_DropMoneyYes`, 0x1407bc3a0) : montant > 0 ramené à l'or
//! porté, AGPMITEM op 15, puis `INV_CloseDropMoney` ; la boîte se ferme à l'ouverture d'un échange (`PT_OpenUIEvent`).
//!
//! L'équipement porté s'affiche aussi sur le modèle du joueur ; armes et boucliers (`Part` 9 et 10) sont posés
//! sur les nœuds HAnim des mains (voir `worn.rs`). Métamorphosé, le modèle n'est pas redessiné ; sous métamorphose ou évolution, les
//! demandes passent d'abord le contrôle `FUN_1401bca10` d'`app_morph.rs` (`item_requests`, `/porter`, `/ranger`).

use super::App;
use crate::assets::Assets;
use crate::hud::{EquippedItem, HudState, ItemDrag, ItemUi};
use crate::net::NetLink;
use crate::scene::{entity_meshes_with_equipment, item_name_for_tid};
use crate::ui::UiState;
use archrust_netclient::items::{status, Grid, ItemCommand};
use archrust_netclient::world::{EquipmentView, ItemRecord};
use archrust_netclient::{Command, WorldEvent};
use glam::Mat4;
use std::collections::HashMap;

/// Inventaire : cinq sacs de cinq lignes et cinq colonnes, comme `UI_Inventory`.
const BAGS: i16 = 5;
const ROWS: i16 = 5;
const COLS: i16 = 5;

/// `Type` d'`ItemTemplateAll.ini` : objet qui se porte.
const TYPE_EQUIP: i32 = 0;
/// `Type` d'`ItemTemplateAll.ini` : objet qui s'utilise (potion, parchemin…).
const TYPE_USABLE: i32 = 1;
/// Partie du corps du casque (`Part` 3, colonne « Head » des options d'objets).
const PART_HEAD: i32 = 3;

/// Colonnes utiles d'un modèle d'objet.
#[derive(Debug, Clone, Copy, Default)]
struct ItemTemplate {
    kind: Option<i32>,
    part: Option<i32>,
}

#[derive(Default)]
pub struct ItemsGlue {
    templates: Option<HashMap<i32, ItemTemplate>>,
    /// Messages des événements d'interface (`[EventMap]`).
    events: Option<HashMap<String, String>>,
    /// Fenêtre du personnage (`Character_Status`) ouverte.
    pub show_character: bool,
    /// Objet dont la destruction attend l'accord du joueur.
    destroy: Option<i32>,
    /// Pile à séparer et quantité choisie.
    split: Option<(i32, i32)>,
    /// Point de retour d'un parchemin aller-retour mémorisé par le serveur.
    return_enabled: bool,
    /// `UI_DropMoneyFromInventory` ouverte et montant saisi.
    pub drop_money: Option<i64>,
}

impl ItemsGlue {
    fn template(&mut self, assets: &Assets, tid: Option<i32>) -> ItemTemplate {
        let map = self.templates.get_or_insert_with(|| load_templates(assets));
        tid.and_then(|t| map.get(&t).copied()).unwrap_or_default()
    }
}

/// `Type` et `Part` de chaque modèle (colonnes nommées par l'en-tête `[]`).
fn load_templates(assets: &Assets) -> HashMap<i32, ItemTemplate> {
    let Ok(t) = assets.table("ini", "ItemTemplateAll.ini") else {
        return HashMap::new();
    };
    let column = |name: &str| {
        t.section("")
            .and_then(|h| h.entries.iter().find(|(_, v)| v.eq_ignore_ascii_case(name)).map(|(k, _)| k.clone()))
    };
    let (kind, part) = (column("Type"), column("Part"));
    let int = |s: &archrust_data::ini::IniSection, col: &Option<String>| {
        col.as_ref().and_then(|c| s.get(c)).and_then(|v| v.trim().parse::<i32>().ok())
    };
    t.sections
        .iter()
        .filter_map(|s| Some((s.name.parse::<i32>().ok()?, ItemTemplate { kind: int(s, &kind), part: int(s, &part) })))
        .collect()
}

fn item_label(assets: &Assets, item: &ItemRecord) -> String {
    item.template_id
        .and_then(|tid| item_name_for_tid(assets, tid))
        .unwrap_or_default()
}

/// Première case libre de l'inventaire (sac, ligne, colonne).
fn free_cell<'a>(items: impl Iterator<Item = &'a ItemRecord>) -> Option<Grid> {
    let taken: Vec<Grid> = items.filter(|i| i.status == Some(status::INVENTORY)).filter_map(|i| i.grid).collect();
    (0..BAGS)
        .flat_map(|b| (0..ROWS).flat_map(move |r| (0..COLS).map(move |c| [b, r, c])))
        .find(|g| !taken.contains(g))
}

/// Demande pour un objet activé (clic droit, `/utiliser`) : porter, utiliser, ou rien.
fn activate(glue: &mut ItemsGlue, assets: &Assets, item: &ItemRecord) -> Result<ItemCommand, String> {
    if item.status == Some(status::EQUIP) {
        return Ok(ItemCommand::Unequip { iid: item.id, grid: None });
    }
    match glue.template(assets, item.template_id).kind {
        Some(TYPE_EQUIP) => Ok(ItemCommand::Equip(item.id)),
        Some(TYPE_USABLE) | None => Ok(ItemCommand::Use(item.id)),
        Some(_) => Err(format!("« {} » ne s'utilise pas.", item_label(assets, item))),
    }
}

/// Traduit une demande de l'interface en commande, ou en message pour le joueur.
fn request(glue: &mut ItemsGlue, assets: &Assets, items: &HashMap<i32, ItemRecord>, ui_req: ItemUi) -> Option<Result<ItemCommand, String>> {
    match ui_req {
        ItemUi::Activate { iid, .. } => Some(activate(glue, assets, items.get(&iid)?)),
        ItemUi::DropOnBag { drag: ItemDrag { iid, worn: true, .. }, grid } => {
            // Case occupée : le serveur choisit la place.
            let free = !items.values().any(|i| i.status == Some(status::INVENTORY) && i.grid == Some(grid));
            Some(Ok(ItemCommand::Unequip { iid, grid: free.then_some(grid) }))
        }
        ItemUi::DropOnBag { drag, grid } => {
            let item = items.get(&drag.iid)?;
            // Objet du sac du familier (statut 13) : sorti vers cette case, même si elle a les mêmes coordonnées.
            (item.status != Some(status::INVENTORY) || item.grid != Some(grid)).then_some(Ok(ItemCommand::Move { iid: drag.iid, grid }))
        }
        ItemUi::DropOnEquip(drag) => {
            let item = items.get(&drag.iid)?;
            match glue.template(assets, item.template_id).kind {
                Some(TYPE_EQUIP) | None => Some(Ok(ItemCommand::Equip(drag.iid))),
                Some(_) => Some(Err(format!("« {} » ne se porte pas.", item_label(assets, item)))),
            }
        }
        ItemUi::Destroy(iid) => {
            if items.get(&iid).is_some_and(|i| i.status == Some(status::INVENTORY)) {
                glue.destroy = Some(iid);
            }
            None
        }
        ItemUi::Split(iid) => {
            let count = items.get(&iid)?.count.unwrap_or(1);
            if count > 1 {
                glue.split = Some((iid, (count / 2).max(1)));
            }
            None
        }
        // Traité par la maison des ventes (`app_auction.rs`).
        ItemUi::SalesBox => None,
        // Traité par l'inventaire Cash (`app_petbag.rs`).
        ItemUi::CashInventory => None,
        // Traité par le marchand (`app_npc.rs`).
        ItemUi::SellAll(_) => None,
        // Traité par l'inventaire Cash (`app_petbag.rs`).
        ItemUi::ExpandedInventory | ItemUi::ItemLock => None,
        // Traité par `panel` (saisie de discussion).
        ItemUi::Link(_) => None,
    }
}

fn send(net: Option<&NetLink>, cmd: ItemCommand) {
    if let Some(net) = net {
        net.send(Command::Item(cmd));
    }
}

/// Fenêtres et demandes des objets, après l'inventaire et la fenêtre du personnage : demandes de
/// la souris, objet lâché hors des fenêtres, accord de destruction, séparation, retour, icône saisie.
#[allow(clippy::too_many_arguments)]
pub fn panel(
    ctx: &egui::Context,
    glue: &mut ItemsGlue,
    requests: Vec<ItemUi>,
    items: &HashMap<i32, ItemRecord>,
    hud: &mut HudState,
    assets: &Assets,
    net: Option<&NetLink>,
    ui: &mut UiState,
) {
    for r in requests {
        // Lien d'objet : nom du modèle (`AgpdItemTemplate+0x58`), comme FUN_14053dc90.
        if let ItemUi::Link(iid) = r {
            if let Some(name) = items.get(&iid).and_then(|i| i.template_id).and_then(|t| item_name_for_tid(assets, t)) {
                ui.insert_item_link(iid, &name);
            }
            continue;
        }
        match request(glue, assets, items, r) {
            Some(Ok(cmd)) => send(net, cmd),
            // Refus du client : Archonia n'affiche rien.
            Some(Err(text)) => log::debug!("objet : {text}"),
            None => {}
        }
    }
    // Objet du sac lâché ailleurs que sur une fenêtre : destruction, après accord.
    if ctx.input(|i| i.pointer.any_released()) && !ctx.is_pointer_over_area() {
        if let Some(drag) = egui::DragAndDrop::payload::<ItemDrag>(ctx) {
            if !drag.worn && items.contains_key(&drag.iid) {
                glue.destroy = Some(drag.iid);
            }
        }
    }
    crate::hud::draw_drag(ctx, hud, assets);

    if let Some(iid) = glue.destroy {
        let name = items.get(&iid).map(|i| item_label(assets, i));
        // Message de l'[EventMap] d'Archonia (`Action=4:1:-1:`), suivi du nom de l'objet.
        let text = format!("{}___[{}]", super::portal_glue::ui_event_cached(&mut glue.events, assets, "Item_ConfirmDestroyItem"), name.as_deref().unwrap_or_default());
        let answer = crate::hud::confirm_box(ctx, hud, assets, ("destroy", iid), &text);
        match (answer, name) {
            (Some(true), Some(_)) => {
                send(net, ItemCommand::Destroy(iid));
                glue.destroy = None;
            }
            (Some(_), _) | (None, None) => glue.destroy = None,
            _ => {}
        }
    }

    if let Some((iid, mut count)) = glue.split {
        let total = items.get(&iid).and_then(|i| i.count).unwrap_or(1);
        let mut n = count as i64;
        let answer = crate::hud::draw_split(ctx, hud, assets, &mut n, (total - 1).max(1) as i64);
        count = n.clamp(0, i32::MAX as i64) as _;
        glue.split = Some((iid, count));
        match answer {
            Some(true) if total > 1 => {
                match free_cell(items.values()) {
                    Some(grid) => send(net, ItemCommand::Split { iid, count: count.clamp(1, total - 1), grid }),
                    // Inventaire plein : `INV_MSG_Full` de l'[EventMap].
                    None => hud.push_system(&super::portal_glue::ui_event_cached(&mut glue.events, assets, "INV_MSG_Full")),
                }
                glue.split = None;
            }
            Some(_) => glue.split = None,
            None if total <= 1 => glue.split = None,
            None => {}
        }
    }

    // Or à jeter : clic sur l'or de l'inventaire, puis `Inventory_DropMoneyYes`.
    if std::mem::take(&mut hud.drop_money_request) {
        glue.drop_money = Some(0);
    }
    if let Some(mut amount) = glue.drop_money {
        let money = hud.stats.money.unwrap_or(0).max(0);
        let answer = crate::hud::draw_drop_money(ctx, hud, assets, &mut amount, money);
        glue.drop_money = Some(amount.clamp(0, money));
        match answer {
            Some(true) => {
                let amount = amount.min(money).min(i32::MAX as i64);
                if amount > 0 {
                    send(net, ItemCommand::DropMoney(amount as i32));
                }
                glue.drop_money = None;
            }
            Some(false) => glue.drop_money = None,
            None => {}
        }
    }

    // Pas de bouton de retour : Archonia enregistre `Item_OpenReturnScrollUI` mais aucune fenêtre
    // de son fichier d'interface ne l'appelle. Le retour passe par `/retour`.
}

impl App {
    /// Objets portés par le joueur, avec leur partie du corps, pour la fenêtre du personnage.
    pub(super) fn items_equipped(&mut self) -> Vec<EquippedItem> {
        let mut worn: Vec<&ItemRecord> = self.items.values().filter(|i| i.status == Some(status::EQUIP)).collect();
        worn.sort_by_key(|i| i.id);
        worn.into_iter()
            .map(|i| EquippedItem {
                item: i.clone(),
                name: item_label(&self.assets, i),
                part: self.item_ui.template(&self.assets, i.template_id).part,
            })
            .collect()
    }

    /// Confirmation d'utilisation et point de retour d'un parchemin aller-retour.
    pub(super) fn on_item_event(&mut self, ev: WorldEvent) {
        match ev {
            WorldEvent::ItemUsed { tid, user, .. } => {
                let mine = self.player.as_ref().is_some_and(|p| Some(p.cid) == user);
                if let (true, Some(tid)) = (mine || user.is_none(), tid) {
                    log::debug!("objet {tid} utilisé");
                }
            }
            WorldEvent::ReturnPoint { enabled } => {
                self.item_ui.return_enabled = enabled;
                // Archonia n'écrit rien dans la discussion (voir plus haut : pas de fenêtre non plus).
                if enabled {
                    log::info!("point de départ mémorisé (parchemin aller-retour)");
                }
            }
            _ => {}
        }
    }

    /// L'équipement porté s'affiche sur le modèle du joueur : modèle rechargé quand il change. Armes et
    /// boucliers vont dans les mains (voir `worn`) ; le casque est laissé de côté quand la case
    /// « Afficher le casque » des options est décochée ; un objet à durabilité nulle n'est pas dessiné
    /// (`worn::durability_hides`, durabilité reçue par `app_repair.rs`).
    pub(super) fn items_frame(&mut self) {
        let (glue, assets) = (&mut self.item_ui, &self.assets);
        let helmet = self.options.display.helmet;
        let durability = &self.repair.durability;
        let mut worn: Vec<EquipmentView> = self
            .items
            .values()
            .filter(|i| i.status == Some(status::EQUIP))
            .filter(|i| glue.template(assets, i.template_id).part.is_none_or(|p| helmet || p != PART_HEAD))
            .filter(|i| !i.template_id.and_then(|t| crate::worn::item_look(assets, t)).is_some_and(|l| crate::worn::durability_hides(&l, durability.get(&i.id).copied())))
            .filter_map(|i| Some(EquipmentView { item_id: i.id, template_id: i.template_id?, count: i.count.unwrap_or(1) as i16 }))
            .collect();
        worn.sort_by_key(|e| e.item_id);
        let Some(player) = self.player.as_ref() else { return };
        // Métamorphosé : rien n'est redessiné ; l'op 12 rend le modèle d'origine, puis ce rechargement pose
        // l'équipement changé pendant la forme (voir `app_morph.rs`).
        if player.cid == 0 || player.equipment == worn || self.morph_frozen_model(player.cid) {
            return;
        }
        let Some(gpu) = self.gpu.as_mut() else { return };
        let fallback = gpu.player_marker.clone();
        let meshes = entity_meshes_with_equipment(&mut gpu.renderer, &self.assets, player.tid, player.head, &worn, &fallback)
            .unwrap_or_else(|err| {
                log::warn!("équipement du joueur (TID {}) : {err:#}", player.tid);
                vec![(fallback.clone(), Mat4::IDENTITY)]
            });
        log::info!("équipement du joueur : {} objet(s) porté(s), {} maillage(s)", worn.len(), meshes.len());
        if let Some(p) = self.player.as_mut() {
            p.meshes = meshes;
            p.equipment = worn;
        }
    }

    /// Objet du joueur dont le nom contient `wanted` (porté si `worn`), le plus petit identifiant
    /// d'abord.
    fn find_item(&self, wanted: &str, worn: Option<bool>) -> Option<ItemRecord> {
        let wanted = wanted.trim().to_lowercase();
        let mut found: Vec<&ItemRecord> = self
            .items
            .values()
            .filter(|i| matches!(i.status, Some(status::INVENTORY | status::EQUIP)))
            .filter(|i| worn.is_none_or(|w| (i.status == Some(status::EQUIP)) == w))
            .filter(|i| {
                wanted.is_empty()
                    || i.template_id.map(|t| t.to_string()) == Some(wanted.clone())
                    || item_label(&self.assets, i).to_lowercase().contains(&wanted)
            })
            .collect();
        found.sort_by_key(|i| i.id);
        found.first().map(|i| (*i).clone())
    }

    /// `/perso`, `/utiliser`, `/porter`, `/ranger`, `/detruire`, `/retour`.
    pub(super) fn items_slash(&mut self, cmd: &str, arg: &str) -> bool {
        let need = |s: &mut Self, usage: &str| s.ui.push_chat(format!("[objet] usage : {usage}"));
        match cmd {
            "/perso" | "/char" | "/personnage" => self.item_ui.show_character = !self.item_ui.show_character,
            "/utiliser" | "/use" | "/porter" | "/equip" | "/ranger" | "/unequip" | "/detruire" | "/détruire" | "/destroy" => {
                if arg.trim().is_empty() {
                    need(self, &format!("{cmd} nom de l'objet (ou TID)"));
                    return true;
                }
                let worn = match cmd {
                    "/ranger" | "/unequip" => Some(true),
                    "/porter" | "/equip" | "/detruire" | "/détruire" | "/destroy" => Some(false),
                    _ => None,
                };
                let Some(item) = self.find_item(arg, worn) else {
                    self.ui.push_chat(format!("[objet] Aucun objet « {} » dans l'inventaire.", arg.trim()));
                    return true;
                };
                let label = item_label(&self.assets, &item);
                // Sous métamorphose ou évolution : contrôle `FUN_1401bca10` (voir `app_morph.rs`), sans message.
                let equip = match cmd {
                    "/ranger" | "/unequip" => Some(false),
                    "/porter" | "/equip" => Some(true),
                    _ => None,
                };
                if equip.is_some_and(|e| self.morph_refuses_equip(&item, e)) {
                    log::info!("objet {} : {cmd} refusé sous la forme courante", item.id);
                    return true;
                }
                let cmd = match cmd {
                    "/ranger" | "/unequip" => Ok(ItemCommand::Unequip { iid: item.id, grid: None }),
                    "/porter" | "/equip" => Ok(ItemCommand::Equip(item.id)),
                    "/detruire" | "/détruire" | "/destroy" => Ok(ItemCommand::Destroy(item.id)),
                    _ => activate(&mut self.item_ui, &self.assets, &item),
                };
                match cmd {
                    Ok(c) => {
                        self.ui.push_chat(format!("[objet] {label} : demande envoyée."));
                        send(self.net.as_ref(), c);
                    }
                    Err(text) => self.ui.push_chat(format!("[objet] {text}")),
                }
            }
            "/jeteror" | "/dropgold" => match arg.trim() {
                "" => self.item_ui.drop_money = Some(0),
                n => match n.parse::<i64>() {
                    Ok(v) if v > 0 => send(self.net.as_ref(), ItemCommand::DropMoney(v.min(self.hud.stats.money.unwrap_or(0)).min(i32::MAX as i64) as i32)),
                    _ => self.ui.push_chat(format!("[objet] usage : {cmd} [montant]")),
                },
            },
            "/retour" | "/return" => {
                if !self.item_ui.return_enabled {
                    self.ui.push_chat("[objet] Aucun point de départ mémorisé (parchemin aller-retour).");
                }
                send(self.net.as_ref(), ItemCommand::Return);
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bag(id: i32, grid: Grid) -> ItemRecord {
        ItemRecord { operation: 0, id, template_id: Some(1), owner_cid: Some(7), count: Some(1), status: Some(2), grid: Some(grid) }
    }

    #[test]
    fn dernier_emplacement_et_corbeille() {
        let mut items: HashMap<i32, ItemRecord> = (0..125).map(|n| {
            let i = bag(n + 1, [n as i16 / 25, n as i16 / 5 % 5, n as i16 % 5]);
            (i.id, i)
        }).collect();
        assert_eq!(free_cell(items.values()), None);
        items.remove(&125);
        assert_eq!(free_cell(items.values()), Some([4, 4, 4]));
        let mut glue = ItemsGlue::default();
        let assets = Assets::new(None, &[]);
        assert!(request(&mut glue, &assets, &items, ItemUi::Destroy(1)).is_none());
        assert_eq!(glue.destroy, Some(1), "confirmation avant envoi");
        glue.destroy = None;
        items.get_mut(&1).unwrap().status = Some(status::EQUIP);
        assert!(request(&mut glue, &assets, &items, ItemUi::Destroy(1)).is_none());
        assert_eq!(glue.destroy, None, "un objet porté ne va pas à la corbeille");
    }

    #[test]
    fn case_libre_et_demandes() {
        let mut items: HashMap<i32, ItemRecord> = [bag(1, [0, 0, 0]), bag(2, [0, 0, 1])].into_iter().map(|i| (i.id, i)).collect();
        assert_eq!(free_cell(items.values()), Some([0, 0, 2]));
        let assets = Assets::new(None, &[]);
        let mut glue = ItemsGlue::default();
        // Déplacement vers sa propre case : rien ; vers une autre : op 2.
        let drag = ItemDrag { iid: 1, tid: 1, worn: false, bank: false };
        assert!(request(&mut glue, &assets, &items, ItemUi::DropOnBag { drag, grid: [0, 0, 0] }).is_none());
        assert_eq!(
            request(&mut glue, &assets, &items, ItemUi::DropOnBag { drag, grid: [1, 2, 3] }),
            Some(Ok(ItemCommand::Move { iid: 1, grid: [1, 2, 3] }))
        );
        // Objet porté lâché sur une case prise : place choisie par le serveur.
        items.insert(3, ItemRecord { status: Some(3), grid: None, ..bag(3, [0, 0, 0]) });
        let worn = ItemDrag { iid: 3, tid: 1, worn: true, bank: false };
        assert_eq!(
            request(&mut glue, &assets, &items, ItemUi::DropOnBag { drag: worn, grid: [0, 0, 1] }),
            Some(Ok(ItemCommand::Unequip { iid: 3, grid: None }))
        );
        assert_eq!(
            request(&mut glue, &assets, &items, ItemUi::Activate { iid: 3, worn: true }),
            Some(Ok(ItemCommand::Unequip { iid: 3, grid: None }))
        );
        // Séparer : fenêtre de quantité ouverte sur la moitié.
        items.get_mut(&1).unwrap().count = Some(10);
        assert!(request(&mut glue, &assets, &items, ItemUi::Split(1)).is_none());
        assert_eq!(glue.split, Some((1, 5)));
    }
}
