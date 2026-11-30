//! Macros de compétences d'Archonia (AgcmUISkillMacro, ajout d'Archonia gardé). Fenêtres : `hud_skillmacro.rs`.
//!
//! Comportement relevé dans Archonia (sha256 e9c7609b…, détail dans les notes `re-macros.md`) :
//!
//! * **Données** : 5 profils par personnage, 10 macros (« configs ») par profil, 50 emplacements par macro
//!   (la fenêtre en montre 30 : `KeyIcon0…29`). Un emplacement est une compétence (TID, type 1), un objet
//!   consommable (identifiant d'objet, type 2) ou une touche du clavier à appuyer (VK + VK du modificateur, type 3).
//! * **Fichier** `ini\SkillMacro_<nom>.dat` (`FUN_140664670` : octets hors `[0-9A-Za-z_]` → `_%02X` ;
//!   `FUN_1406729b0` écriture, `FUN_140668aa0` lecture) : u32 version 9, u32 nombre de profils (5), u32 profil
//!   actif, 5 profils de 0x2940 octets, u32 cadence (0 CLASSIC, 1 SMART). Profil : nom[0x20], 10 configs de
//!   0x410 octets (nom[0x20], TID[50], u32 utilisée, u32 mode, objet[50], type[50], VK[50], VK modificateur[50]),
//!   i32 config courante (-1), u32 mode courant, u32[10] modificateur du raccourci (0 aucun, 1 Maj, 2 Ctrl, 3 Alt,
//!   4 Ctrl+Maj), u32[10] code DIK du raccourci (0 : aucun), u32[10] ForcePvP.
//! * **Raccourcis** : Ctrl+M (`Hotkey=2:50`) ouvre la fenêtre ; Ctrl+Maj+M (« Toggle Skill Macro »,
//!   `FUN_1406665d0`) bascule la macro courante ; chaque config a son raccourci (`SkillMacro TriggerSlot<i>`,
//!   `FUN_1406737b0`, anti-rebond 250 ms) qui la charge puis : Toggle démarre / arrête, Hold démarre (arrêt après
//!   deux images sans la touche), RunOnce fait un seul passage.
//! * **Déroulé** (CLASSIC, `FUN_14066ef30` / `FUN_140670530`) : un tick au plus toutes les 25 ms, une action par
//!   tick, parcours circulaire depuis un curseur ; compétence en recharge ou refusée sautée tout de suite ; objet
//!   utilisé puis bloqué `Use Interval` (250 ms par défaut) ; touche : 50 ms entre deux ; rien de prêt : repos
//!   jusqu'au plus proche plancher, 250 ms au plus. Arrêt à la mort. ForcePvP : compétences lancées en attaque
//!   forcée (comme Ctrl tenu) et Ctrl ajouté aux touches tant que la première action n'est pas partie.
//! * **Grille** : compétence connue ou objet consommable (`ItemType` 1, sinon « Only consumable items can be added
//!   to a macro. ») lâché sur une case (remplacée, doublons admis) ; clic gauche ou droit : case vidée.
//!   « REC KEYS » : chaque touche 0, 3…9, -, =, * (1 et 2 seulement avec Tab, Tab+1…5) remplit la première case
//!   libre ; « Clear Keys » (`SkillMacro Start`) vide la grille, « Reset » (`SkillMacro Stop`) remet la macro par
//!   défaut.
//! * Commandes `macrolog` (journal `LOG\Macro\SkillMacroTrace-AAAAMMJJ.txt`) et `macromode` (CLASSIC / SMART).
//!
//! Écarts : la cadence SMART (« beta », sorts suivis jusqu'à la réponse du serveur) est gardée dans le fichier
//! mais déroulée comme CLASSIC ; les boutons de souris (milieu, X1, X2) ne servent pas de raccourci ; les touches
//! simulées passent par la table des touches d'ArchRust (`app_hotkey.rs`) au lieu de `keybd_event` ; une compétence
//! envoyée est bloquée 250 ms (la recharge n'arrive qu'avec la réponse du serveur, Archonia la pose à l'envoi) ;
//! REC KEYS remplit les 30 cases visibles (Archonia : les 50, dont 20 invisibles) ; la reprise de
//! l'attaque normale après un sort, la séquence Ctrl+touche jusqu'à l'hostilité d'un joueur et l'option
//! « ClickStopMacro » ne sont pas reprises ; les anciennes versions du fichier (1, 2, 7, 8) ne sont pas converties.

use super::App;
use crate::assets::Assets;
use crate::hud::{HudState, MacroCell, MacroUi, MacroView, MACRO_CELLS, MACRO_ROWS};
use crate::ui::UiState;
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;
use winit::keyboard::{KeyCode, ModifiersState};

pub const FILE_VERSION: u32 = 9;
pub const PROFILES: usize = 5;
pub const CONFIGS: usize = 10;
pub const SLOTS: usize = 50;
const NAME_SIZE: usize = 0x20;
const CONFIG_SIZE: usize = 0x410;
const PROFILE_SIZE: usize = 0x2940;

/// Types d'emplacement.
pub mod slot_kind {
    pub const EMPTY: u32 = 0;
    pub const SKILL: u32 = 1;
    pub const ITEM: u32 = 2;
    pub const KEY: u32 = 3;
}

/// Modes d'une macro.
pub mod mode {
    pub const TOGGLE: u32 = 0;
    pub const HOLD: u32 = 1;
    pub const RUN_ONCE: u32 = 2;
}

/// Libellés des modes (`SkillMacro_Mode`).
const MODE_NAMES: [&str; 3] = ["Toggle", "Hold", "Run Once"];

/// VK des modificateurs d'une touche enregistrée.
const VK_TAB: u32 = 0x09;
const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;

/// Délais (ms) relevés dans le tick.
const TICK_MS: u64 = 25;
const REST_MS: u64 = 250;
const KEY_GAP_MS: u64 = 50;
const ITEM_FLOOR_MS: u64 = 250;
const SKILL_FLOOR_MS: u64 = 250;
const TRIGGER_DEBOUNCE_MS: u64 = 250;

/// DIK de la touche M (Ctrl+M, Ctrl+Maj+M).
const DIK_M: u8 = 50;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MacroSlot {
    pub kind: u32,
    pub tid: i32,
    pub item: i32,
    pub vk: u32,
    pub vk_mod: u32,
}

impl MacroSlot {
    /// Case occupée (au chargement, le type 0 avec un TID est une compétence).
    pub fn occupied(&self) -> bool {
        match self.kind {
            slot_kind::EMPTY | slot_kind::SKILL => self.tid > 0,
            slot_kind::ITEM => self.item > 0,
            slot_kind::KEY => self.vk > 0,
            _ => false,
        }
    }

    fn is_skill(&self) -> bool {
        matches!(self.kind, slot_kind::EMPTY | slot_kind::SKILL) && self.tid > 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroConfig {
    pub name: String,
    pub used: bool,
    pub mode: u32,
    pub slots: [MacroSlot; SLOTS],
}

impl Default for MacroConfig {
    fn default() -> Self {
        MacroConfig { name: String::new(), used: false, mode: mode::TOGGLE, slots: [MacroSlot::default(); SLOTS] }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroProfile {
    pub name: String,
    pub configs: Vec<MacroConfig>,
    /// Config courante (-1 : aucune).
    pub current: i32,
    pub mode: u32,
    /// Raccourci de chaque config : modificateur et code DIK (0 : aucun).
    pub hotkey_kind: [u32; CONFIGS],
    pub hotkey_code: [u32; CONFIGS],
    pub force_pvp: [u32; CONFIGS],
}

impl MacroProfile {
    /// Profil par défaut (`FUN_1406652e0`) : « Default », « Profile 2 »… « Profile 5 ».
    pub fn new(index: usize) -> Self {
        let name = if index == 0 { "Default".to_string() } else { format!("Profile {}", index + 1) };
        MacroProfile { name, configs: vec![MacroConfig::default(); CONFIGS], current: -1, mode: mode::TOGGLE, hotkey_kind: [0; CONFIGS], hotkey_code: [0; CONFIGS], force_pvp: [0; CONFIGS] }
    }

    fn hotkey(&self, config: usize) -> Option<(u8, u8)> {
        let code = *self.hotkey_code.get(config)?;
        (code > 0 && code < 256).then(|| (self.hotkey_kind[config] as u8, code as u8))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroFile {
    pub active: usize,
    pub profiles: Vec<MacroProfile>,
    /// Cadence : 0 CLASSIC, 1 SMART.
    pub pacing: u32,
}

impl Default for MacroFile {
    fn default() -> Self {
        MacroFile { active: 0, profiles: (0..PROFILES).map(MacroProfile::new).collect(), pacing: 0 }
    }
}

fn put_name(out: &mut Vec<u8>, name: &str) {
    let mut b: Vec<u8> = name.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).take(NAME_SIZE - 1).collect();
    b.resize(NAME_SIZE, 0);
    out.extend(b);
}

fn get_name(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    b[..end].iter().map(|&c| c as char).collect()
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map_or(0, |x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

fn put_u32s(out: &mut Vec<u8>, values: impl IntoIterator<Item = u32>) {
    for v in values {
        out.extend(v.to_le_bytes());
    }
}

fn encode_config(out: &mut Vec<u8>, c: &MacroConfig) {
    let start = out.len();
    put_name(out, &c.name);
    put_u32s(out, c.slots.iter().map(|s| s.tid as u32));
    put_u32s(out, [u32::from(c.used), c.mode]);
    put_u32s(out, c.slots.iter().map(|s| s.item as u32));
    put_u32s(out, c.slots.iter().map(|s| s.kind));
    put_u32s(out, c.slots.iter().map(|s| s.vk));
    put_u32s(out, c.slots.iter().map(|s| s.vk_mod));
    debug_assert_eq!(out.len() - start, CONFIG_SIZE);
}

fn decode_config(b: &[u8]) -> MacroConfig {
    let mut c = MacroConfig { name: get_name(&b[..NAME_SIZE]), used: u32_at(b, 0xe8) != 0, mode: u32_at(b, 0xec), ..Default::default() };
    for (i, s) in c.slots.iter_mut().enumerate() {
        *s = MacroSlot { tid: u32_at(b, 0x20 + i * 4) as i32, item: u32_at(b, 0xf0 + i * 4) as i32, kind: u32_at(b, 0x1b8 + i * 4), vk: u32_at(b, 0x280 + i * 4), vk_mod: u32_at(b, 0x348 + i * 4) };
        if s.kind == slot_kind::EMPTY && s.tid > 0 {
            s.kind = slot_kind::SKILL;
        }
    }
    if c.mode > mode::RUN_ONCE {
        c.mode = mode::TOGGLE;
    }
    c
}

/// Contenu du fichier `SkillMacro_*.dat` (version 9).
pub fn encode_file(f: &MacroFile) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + PROFILES * PROFILE_SIZE);
    put_u32s(&mut out, [FILE_VERSION, PROFILES as u32, f.active.min(PROFILES - 1) as u32]);
    for (i, p) in f.profiles.iter().chain(std::iter::repeat(&MacroProfile::new(0))).take(PROFILES).enumerate() {
        let start = out.len();
        let fallback = MacroProfile::new(i);
        put_name(&mut out, if p.name.is_empty() { &fallback.name } else { &p.name });
        for k in 0..CONFIGS {
            encode_config(&mut out, p.configs.get(k).unwrap_or(&MacroConfig::default()));
        }
        put_u32s(&mut out, [p.current as u32, p.mode]);
        put_u32s(&mut out, p.hotkey_kind);
        put_u32s(&mut out, p.hotkey_code);
        put_u32s(&mut out, p.force_pvp);
        debug_assert_eq!(out.len() - start, PROFILE_SIZE);
    }
    put_u32s(&mut out, [f.pacing]);
    out
}

/// Fichier version 7 à 9 aux profils de 0x2940 octets (version 9) ; autre : profils par défaut.
pub fn decode_file(bytes: &[u8]) -> MacroFile {
    let mut f = MacroFile::default();
    if u32_at(bytes, 0) != FILE_VERSION || bytes.len() < 12 {
        return f;
    }
    let count = (u32_at(bytes, 4) as usize).clamp(1, PROFILES);
    let active = u32_at(bytes, 8) as usize;
    for i in 0..count {
        let o = 12 + i * PROFILE_SIZE;
        let Some(b) = bytes.get(o..o + PROFILE_SIZE) else { break };
        let p = &mut f.profiles[i];
        let name = get_name(&b[..NAME_SIZE]);
        if !name.is_empty() {
            p.name = name;
        }
        for k in 0..CONFIGS {
            let c = NAME_SIZE + k * CONFIG_SIZE;
            p.configs[k] = decode_config(&b[c..c + CONFIG_SIZE]);
        }
        let t = NAME_SIZE + CONFIGS * CONFIG_SIZE;
        p.current = u32_at(b, t) as i32;
        if !(0..CONFIGS as i32).contains(&p.current) {
            p.current = -1;
        }
        p.mode = u32_at(b, t + 4);
        if p.mode > mode::RUN_ONCE {
            p.mode = mode::TOGGLE;
        }
        for k in 0..CONFIGS {
            p.hotkey_kind[k] = u32_at(b, t + 8 + k * 4);
            p.hotkey_code[k] = u32_at(b, t + 0x30 + k * 4);
            p.force_pvp[k] = u32::from(u32_at(b, t + 0x58 + k * 4) != 0);
        }
    }
    if let Some(x) = bytes.get(12 + count * PROFILE_SIZE..12 + count * PROFILE_SIZE + 4) {
        f.pacing = u32::from(u32::from_le_bytes([x[0], x[1], x[2], x[3]]) == 1);
    }
    f.active = if active < PROFILES { active } else { 0 };
    f
}

/// Nom de fichier d'un personnage (`FUN_140664670`) : `SkillMacro_<nom>.dat`, `None` pour un nom vide.
pub fn file_name(character: &str) -> Option<String> {
    let mut safe = String::new();
    for b in character.bytes() {
        if safe.len() > 0xfb {
            break;
        }
        if b.is_ascii_alphanumeric() || b == b'_' {
            safe.push(b as char);
        } else {
            safe.push_str(&format!("_{b:02X}"));
        }
    }
    (!safe.is_empty()).then(|| format!("SkillMacro_{safe}.dat"))
}

/// Dossier `ini` du jeu (même casse que celui qui existe), sinon `saved-variables`.
fn ini_dir(game_dir: Option<&Path>, saved_dir: &Path) -> PathBuf {
    let Some(game) = game_dir else { return saved_dir.to_path_buf() };
    std::fs::read_dir(game)
        .ok()
        .and_then(|rd| rd.flatten().map(|e| e.path()).find(|p| p.is_dir() && p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("ini"))))
        .unwrap_or_else(|| game.join("ini"))
}

/// Touche admise par « REC KEYS » (`FUN_1406659d0` : caractère de `MapVirtualKey(vk, 2)`) : 0, 3…9, -, =, * ;
/// avec Tab, seulement 1…5.
pub fn recordable(vk: u32, vk_mod: u32) -> bool {
    let ch = match vk {
        0x30..=0x39 => vk as u8 as char,
        0xbd => '-',
        0xbb => '=',
        0x6a => '*',
        _ => return false,
    };
    if vk_mod == VK_TAB {
        return ('1'..='5').contains(&ch);
    }
    matches!(ch, '0' | '3'..='9' | '-' | '=' | '*')
}

/// Texture d'une touche enregistrée (`FUN_1406719f0`) : `<t|s|c|a><touche>icon.png`.
pub fn key_icon(vk: u32, vk_mod: u32) -> Option<String> {
    let m = match vk_mod {
        VK_TAB => "t",
        VK_SHIFT => "s",
        VK_CONTROL => "c",
        VK_MENU => "a",
        _ => "",
    };
    let k = match vk {
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0xbd => "dash".into(),
        0xbb | 0x6a => "equal".into(),
        _ => return None,
    };
    Some(format!("{m}{k}icon.png"))
}

/// Libellé court d'une touche enregistrée (« Tab+1 »).
pub fn key_text(vk: u32, vk_mod: u32) -> String {
    let m = match vk_mod {
        VK_TAB => "Tab+",
        VK_SHIFT => "Shift+",
        VK_CONTROL => "Ctrl+",
        VK_MENU => "Alt+",
        _ => "",
    };
    let k = match vk {
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0xbd => "-".into(),
        0xbb => "=".into(),
        0x6a => "*".into(),
        _ => format!("#{vk}"),
    };
    format!("{m}{k}")
}

/// VK d'une touche physique (touches utiles aux macros).
pub fn vk_of(code: KeyCode) -> Option<u32> {
    use KeyCode::*;
    Some(match code {
        Digit0 => 0x30,
        Digit1 => 0x31,
        Digit2 => 0x32,
        Digit3 => 0x33,
        Digit4 => 0x34,
        Digit5 => 0x35,
        Digit6 => 0x36,
        Digit7 => 0x37,
        Digit8 => 0x38,
        Digit9 => 0x39,
        Minus => 0xbd,
        Equal => 0xbb,
        NumpadMultiply => 0x6a,
        Tab => VK_TAB,
        ShiftLeft | ShiftRight => VK_SHIFT,
        ControlLeft | ControlRight => VK_CONTROL,
        AltLeft | AltRight => VK_MENU,
        _ => return None,
    })
}

/// Touche physique d'un VK (inverse de [`vk_of`] pour les touches enregistrables).
fn code_of_vk(vk: u32) -> Option<KeyCode> {
    use KeyCode::*;
    Some(match vk {
        0x30 => Digit0,
        0x31 => Digit1,
        0x32 => Digit2,
        0x33 => Digit3,
        0x34 => Digit4,
        0x35 => Digit5,
        0x36 => Digit6,
        0x37 => Digit7,
        0x38 => Digit8,
        0x39 => Digit9,
        0xbd => Minus,
        0xbb => Equal,
        0x6a => NumpadMultiply,
        _ => return None,
    })
}

/// Issue d'un lancer de compétence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cast {
    /// Commande envoyée au serveur.
    Sent,
    /// Acceptée sans envoi (repère d'une compétence au sol…) : plancher de 250 ms.
    #[allow(dead_code)]
    Held,
    /// Refus local (recharge, cible, état) : case suivante.
    Refused,
}

/// Ce que la macro demande au jeu.
pub trait MacroHost {
    fn cast(&mut self, tid: i32, forced: bool) -> Cast;
    /// Utilise l'objet : délai de réutilisation (ms) si l'objet est parti.
    fn use_item(&mut self, item: i32) -> Option<u64>;
    fn press(&mut self, vk: u32, vk_mod: u32) -> bool;
}

/// Fin de l'activation, rendue au moteur pour son message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    RunOnceComplete,
}

/// État d'exécution (this+0x1d00, 0xec10, 0xec28, 0x1268c…).
#[derive(Debug, Clone)]
pub struct Runner {
    pub active: bool,
    pub cursor: usize,
    restart: bool,
    pub run_once: bool,
    /// ForcePvP armé pour l'activation en cours (this+0x127bc).
    force_armed: bool,
    /// ForcePvP de la config (this+0x12790).
    force_config: bool,
    floors: [u64; SLOTS],
    key_gate: u64,
    next_tick: u64,
}

impl Default for Runner {
    fn default() -> Self {
        Runner { active: false, cursor: 0, restart: false, run_once: false, force_armed: false, force_config: false, floors: [0; SLOTS], key_gate: 0, next_tick: 0 }
    }
}

impl Runner {
    /// `FUN_140672ed0` : marche / arrêt.
    pub fn set_active(&mut self, on: bool, force_pvp: bool) {
        self.active = on;
        self.cursor = 0;
        self.restart = on;
        self.run_once = false;
        self.force_config = force_pvp;
        self.force_armed = on && force_pvp;
        if on {
            self.floors = [0; SLOTS];
            self.key_gate = 0;
            self.next_tick = 0;
        }
    }

    /// `FUN_1406725c0` : un seul passage.
    pub fn start_run_once(&mut self, force_pvp: bool) {
        self.set_active(true, force_pvp);
        self.restart = false;
        self.run_once = true;
    }

    /// Tick dû à `now` (idle : au plus toutes les 25 ms).
    pub fn due(&mut self, now: u64) -> bool {
        if !self.active || now < self.next_tick {
            return false;
        }
        self.next_tick = now + TICK_MS;
        true
    }

    fn forced(&self, ctrl_held: bool) -> bool {
        ctrl_held || self.force_armed || self.force_config
    }

    fn try_skill(&mut self, i: usize, s: &MacroSlot, now: u64, ctrl_held: bool, host: &mut dyn MacroHost) -> bool {
        if now < self.floors[i] {
            return false;
        }
        match host.cast(s.tid, self.forced(ctrl_held)) {
            // Archonia pose la recharge dès l'envoi (`skill+0x150`) ; ArchRust ne la connaît qu'à la réponse du
            // serveur (op 7) : plancher de 250 ms en attendant, comme un lancer non envoyé.
            Cast::Sent | Cast::Held => {
                self.floors[i] = now + SKILL_FLOOR_MS;
                self.force_armed = false;
                true
            }
            Cast::Refused => false,
        }
    }

    fn try_item(&mut self, i: usize, s: &MacroSlot, now: u64, host: &mut dyn MacroHost) -> bool {
        if now < self.floors[i] {
            return false;
        }
        match host.use_item(s.item) {
            Some(delay) => {
                self.floors[i] = now + if delay > 0 { delay } else { ITEM_FLOOR_MS };
                true
            }
            None => false,
        }
    }

    /// Touche : `Err(())` si l'anti-rafale impose d'attendre.
    fn try_key(&mut self, s: &MacroSlot, now: u64, host: &mut dyn MacroHost) -> Result<bool, ()> {
        if now < self.key_gate {
            self.next_tick = self.key_gate;
            return Err(());
        }
        // ForcePvP armé : Ctrl ajouté à une touche sans modificateur.
        let m = if s.vk_mod == 0 && self.force_armed { VK_CONTROL } else { s.vk_mod };
        if host.press(s.vk, m) {
            self.key_gate = now + KEY_GAP_MS;
            self.force_armed = false;
            return Ok(true);
        }
        Ok(false)
    }

    /// Tick CLASSIC (`FUN_140670530`) sur les emplacements de la config courante.
    pub fn tick(&mut self, slots: &[MacroSlot; SLOTS], now: u64, ctrl_held: bool, host: &mut dyn MacroHost) -> Option<RunEnd> {
        if !self.active {
            return None;
        }
        if self.run_once {
            return self.tick_run_once(slots, now, ctrl_held, host);
        }
        if self.restart {
            let Some(first) = slots.iter().position(|s| s.occupied()) else { return None };
            self.cursor = first;
            self.restart = false;
        }
        for k in 0..SLOTS {
            let i = (self.cursor + k) % SLOTS;
            let s = slots[i];
            if !s.occupied() {
                continue;
            }
            let done = match s.kind {
                slot_kind::ITEM => self.try_item(i, &s, now, host),
                slot_kind::KEY => match self.try_key(&s, now, host) {
                    Err(()) => {
                        self.cursor = i;
                        return None;
                    }
                    Ok(d) => d,
                },
                _ => self.try_skill(i, &s, now, ctrl_held, host),
            };
            if done {
                self.cursor = (i + 1) % SLOTS;
                return None;
            }
        }
        // Rien de lancé : repos jusqu'au plus proche plancher, 250 ms au plus.
        let mut next = now + REST_MS;
        for (i, s) in slots.iter().enumerate() {
            if s.occupied() && self.floors[i] > now && self.floors[i] < next {
                next = self.floors[i];
            }
        }
        self.next_tick = self.next_tick.max(next).max(now + TICK_MS);
        None
    }

    /// Passage unique (mode 2) : jusqu'à la dernière case occupée, compétences pas prêtes sautées.
    fn tick_run_once(&mut self, slots: &[MacroSlot; SLOTS], now: u64, ctrl_held: bool, host: &mut dyn MacroHost) -> Option<RunEnd> {
        let Some(last) = slots.iter().rposition(|s| s.occupied()) else {
            self.set_active(false, false);
            return Some(RunEnd::RunOnceComplete);
        };
        while self.cursor <= last {
            let i = self.cursor;
            let s = slots[i];
            if !s.occupied() {
                self.cursor += 1;
                continue;
            }
            match s.kind {
                slot_kind::KEY => match self.try_key(&s, now, host) {
                    Err(()) => return None,
                    Ok(_) => {
                        self.cursor += 1;
                        return None;
                    }
                },
                slot_kind::ITEM => {
                    let done = self.try_item(i, &s, now, host);
                    self.cursor += 1;
                    if done {
                        return None;
                    }
                }
                _ => {
                    let done = self.try_skill(i, &s, now, ctrl_held, host);
                    self.cursor += 1;
                    if done {
                        return None;
                    }
                }
            }
        }
        self.set_active(false, false);
        Some(RunEnd::RunOnceComplete)
    }
}

/// Saisie au clavier en cours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Capture {
    None,
    /// « REC » : prochaine touche = raccourci de la config.
    Hotkey,
    /// « REC KEYS » : touches enregistrées dans la grille.
    Keys,
}

impl Default for Capture {
    fn default() -> Self {
        Capture::None
    }
}

pub struct SkillMacroGlue {
    pub show: bool,
    file: MacroFile,
    /// Grille de travail (this+0x1788) et config courante (this+0x12590).
    work: [MacroSlot; SLOTS],
    current: Option<usize>,
    mode: u32,
    force_pvp: bool,
    name_edit: String,
    profile_edit: String,
    capture: Capture,
    runner: Runner,
    /// Hold : images consécutives sans la touche (this+0x12678).
    hold_released: u32,
    hold_prev: bool,
    /// Anti-rebond des raccourcis de config (this+0x127d8).
    last_trigger: [u64; CONFIGS],
    /// Touches tenues (DIK) et modificateurs.
    held: HashMap<u8, bool>,
    /// Dernier modificateur pressé encore tenu pour « REC KEYS » (VK, ordre d'appui).
    rec_mods: Vec<u32>,
    /// Personnage dont le fichier est chargé et chemin du fichier.
    owner: Option<String>,
    path: Option<PathBuf>,
    /// Journal `macrolog`.
    trace: bool,
    epoch: Option<Instant>,
    was_dead: bool,
    pending: Vec<MacroUi>,
    /// Messages du système pour le chat.
    messages: Vec<String>,
}

impl Default for SkillMacroGlue {
    fn default() -> Self {
        SkillMacroGlue {
            show: false,
            file: MacroFile::default(),
            work: [MacroSlot::default(); SLOTS],
            current: None,
            mode: mode::TOGGLE,
            force_pvp: false,
            name_edit: String::new(),
            profile_edit: String::new(),
            capture: Capture::None,
            runner: Runner::default(),
            hold_released: 0,
            hold_prev: false,
            last_trigger: [0; CONFIGS],
            held: HashMap::new(),
            rec_mods: Vec::new(),
            owner: None,
            path: None,
            trace: false,
            epoch: None,
            was_dead: false,
            pending: Vec::new(),
            messages: Vec::new(),
        }
    }
}

impl SkillMacroGlue {
    fn now(&mut self) -> u64 {
        self.epoch.get_or_insert_with(Instant::now).elapsed().as_millis() as u64
    }

    fn profile(&self) -> &MacroProfile {
        &self.file.profiles[self.file.active.min(PROFILES - 1)]
    }

    fn profile_mut(&mut self) -> &mut MacroProfile {
        let a = self.file.active.min(PROFILES - 1);
        &mut self.file.profiles[a]
    }

    fn say(&mut self, text: impl Into<String>) {
        let t = text.into();
        self.log(&t);
        self.messages.push(t);
    }

    /// Ligne du journal `LOG\Macro\SkillMacroTrace-AAAAMMJJ.txt` (`FUN_14066e000`).
    fn log(&self, text: &str) {
        if !self.trace {
            return;
        }
        let Some(dir) = self.path.as_ref().and_then(|p| p.parent()).and_then(|ini| ini.parent()).map(|g| g.join("LOG").join("Macro")) else { return };
        let (date, time) = local_stamp();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(format!("SkillMacroTrace-{date}.txt"))) {
            let _ = writeln!(f, "[{time}] {text}");
        }
    }

    /// Fermeture (Échap) ; vrai si la fenêtre était ouverte. Fermer arrête l'enregistrement des touches.
    pub fn close_windows(&mut self) -> bool {
        let open = self.show;
        self.show = false;
        if self.capture != Capture::None {
            self.capture = Capture::None;
            self.save();
        }
        open
    }

    pub fn toggle(&mut self) {
        if self.show {
            self.close_windows();
        } else {
            self.show = true;
            self.sync_edits();
        }
    }

    fn sync_edits(&mut self) {
        self.profile_edit = self.profile().name.clone();
        self.name_edit = self.current.map(|k| self.profile().configs[k].name.clone()).unwrap_or_default();
    }

    /// `FUN_140667660` puis `FUN_1406729b0` : état de travail recopié dans le profil, fichier écrit.
    fn save(&mut self) {
        let (current, mode, force) = (self.current, self.mode, self.force_pvp);
        let p = self.profile_mut();
        p.current = current.map_or(-1, |c| c as i32);
        p.mode = mode;
        if let Some(c) = current {
            p.force_pvp[c] = u32::from(force);
        }
        let Some(path) = self.path.clone() else { return };
        if let Err(e) = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&path, encode_file(&self.file))) {
            log::warn!("{} : {e}", path.display());
        }
    }

    /// `FUN_1406686f0` : profil actif → état de travail.
    fn restore(&mut self) {
        let p = self.profile().clone();
        self.current = usize::try_from(p.current).ok().filter(|c| *c < CONFIGS && p.configs[*c].used);
        match self.current {
            Some(c) => self.load_config(c),
            None => {
                self.work = [MacroSlot::default(); SLOTS];
                self.mode = p.mode;
                self.force_pvp = false;
            }
        }
        self.sync_edits();
    }

    /// `FUN_140668800` : config → grille de travail.
    fn load_config(&mut self, k: usize) {
        let p = self.profile();
        let c = p.configs[k].clone();
        self.force_pvp = p.force_pvp[k] != 0;
        self.work = c.slots;
        self.mode = c.mode;
        self.current = Some(k);
    }

    /// `FUN_140672690` : grille de travail → config `k`.
    fn store_config(&mut self, k: usize, name: &str) {
        let (work, mode, force) = (self.work, self.mode, self.force_pvp);
        let p = self.profile_mut();
        let c = &mut p.configs[k];
        c.name = name.chars().take(NAME_SIZE - 1).collect();
        c.used = true;
        c.mode = mode;
        c.slots = work;
        p.force_pvp[k] = u32::from(force);
        self.current = Some(k);
        self.save();
    }

    /// « New Macro », puis « New Macro %d » au premier nombre libre.
    fn new_name(&self) -> String {
        let taken = |n: &str| self.profile().configs.iter().any(|c| c.used && c.name == n);
        if !taken("New Macro") {
            return "New Macro".into();
        }
        (2..).map(|i| format!("New Macro {i}")).find(|n| !taken(n)).unwrap_or_default()
    }

    fn stop(&mut self, reason: Option<&str>) {
        if self.runner.active {
            self.runner.set_active(false, false);
            if let Some(r) = reason {
                self.say(r);
            }
        }
    }

    fn start(&mut self) {
        self.runner.set_active(true, self.force_pvp);
        self.log(&format!("ON config={:?} mode={}", self.current, self.mode));
    }

    /// Raccourci de la config `k` (`FUN_1406737b0`).
    fn trigger(&mut self, k: usize, now: u64) {
        if self.capture == Capture::Hotkey || (self.runner.run_once && self.current == Some(k)) {
            return;
        }
        if now < self.last_trigger[k] + TRIGGER_DEBOUNCE_MS && self.last_trigger[k] != 0 {
            return;
        }
        self.last_trigger[k] = now.max(1);
        if self.current != Some(k) {
            self.stop(None);
            self.load_config(k);
            self.sync_edits();
        }
        match self.mode {
            mode::HOLD => {
                if !self.runner.active {
                    self.start();
                    self.hold_released = 0;
                }
            }
            mode::RUN_ONCE => self.run_once(),
            _ => {
                if self.runner.active {
                    self.stop(Some("Skill Macro stopped."));
                } else {
                    self.start();
                    self.say("Skill Macro started.");
                }
            }
        }
    }

    fn run_once(&mut self) {
        if self.runner.run_once && self.runner.active {
            return;
        }
        if self.work.iter().any(|s| s.occupied() && s.kind != slot_kind::KEY) {
            self.runner.start_run_once(self.force_pvp);
            self.say("Skill Macro: running once.");
        }
    }

    /// `SkillMacro_ToggleMacro` (Ctrl+Maj+M, `FUN_1406665d0`).
    fn toggle_macro(&mut self) {
        if self.capture == Capture::Hotkey || self.mode == mode::HOLD {
            return;
        }
        if self.mode == mode::RUN_ONCE {
            self.run_once();
        } else if self.runner.active {
            self.stop(Some("Skill Macro stopped."));
        } else if self.work.iter().any(|s| s.is_skill()) {
            self.start();
            self.say("Skill Macro started.");
        } else {
            self.say("No skills configured. Add skills to the grid first.");
        }
    }

    /// Hold (idle, étape 7) : touche du raccourci tenue à cette image.
    fn hold_frame(&mut self, held: bool, dead: bool) {
        if self.mode != mode::HOLD {
            self.hold_prev = held;
            return;
        }
        if held && !self.hold_prev && !dead && !self.runner.active {
            self.start();
            self.say("Skill Macro ON (HOLD).");
        }
        if held {
            self.hold_released = 0;
        } else if self.runner.active {
            self.hold_released += 1;
            if self.hold_released >= 2 {
                self.stop(None);
                self.log("OFF (HOLD release)");
            }
        }
        self.hold_prev = held;
    }

    /// Touche du raccourci de la config courante (Ctrl+Maj+M sans raccourci) tenue.
    fn hold_key_down(&self, mods: ModifiersState) -> bool {
        let (k, code) = self.current.and_then(|c| self.profile().hotkey(c)).unwrap_or((super::hotkey_glue::kind::CTRL_SHIFT, DIK_M));
        self.held.get(&code).copied().unwrap_or(false) && super::hotkey_glue::kind_of(mods) == k
    }

    /// Case de la grille (index < 50) vidée.
    fn clear_slot(&mut self, pos: usize) {
        if let Some(s) = self.work.get_mut(pos) {
            *s = MacroSlot::default();
        }
    }

    /// Ajout d'une touche enregistrée dans la première case libre visible.
    fn record_key(&mut self, vk: u32) {
        let vk_mod = self.rec_mods.last().copied().unwrap_or(0);
        if !recordable(vk, vk_mod) {
            return;
        }
        let Some(pos) = self.work.iter().take(MACRO_CELLS).position(|s| !s.occupied()) else {
            self.capture = Capture::None;
            self.say("Key recording stopped: all 30 slots are filled.");
            self.save_current();
            return;
        };
        self.work[pos] = MacroSlot { kind: slot_kind::KEY, vk, vk_mod, ..Default::default() };
        self.say(format!("Recorded {} -> slot {} (click REC KEYS to stop).", key_text(vk, vk_mod), pos + 1));
    }

    /// Grille de travail gardée dans la config courante.
    fn save_current(&mut self) {
        if let Some(k) = self.current {
            let name = self.profile().configs[k].name.clone();
            self.store_config(k, &name);
        }
    }

    fn cells(&self) -> Vec<Option<MacroCell>> {
        self.work
            .iter()
            .take(MACRO_CELLS)
            .map(|s| {
                if !s.occupied() {
                    return None;
                }
                Some(match s.kind {
                    slot_kind::ITEM => MacroCell::Item { tid: s.tid, count: 0 },
                    slot_kind::KEY => MacroCell::Key { label: key_text(s.vk, s.vk_mod), icon: key_icon(s.vk, s.vk_mod) },
                    _ => MacroCell::Skill(s.tid),
                })
            })
            .collect()
    }
}

/// Date et heure locales (`AAAAMMJJ`, `hh:mm:ss.mmm`).
fn local_stamp() -> (String, String) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let offset = local_offset_s();
    let secs = now.as_secs() as i64 + offset;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Jour civil (algorithme des dates grégoriennes proleptiques).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (format!("{y:04}{m:02}{d:02}"), format!("{:02}:{:02}:{:02}.{:03}", rem / 3600, rem % 3600 / 60, rem % 60, now.subsec_millis()))
}

#[cfg(windows)]
fn local_offset_s() -> i64 {
    #[repr(C)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: [u16; 8],
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: [u16; 8],
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetTimeZoneInformation(info: *mut TimeZoneInformation) -> u32;
    }
    let mut info: TimeZoneInformation = unsafe { std::mem::zeroed() };
    let r = unsafe { GetTimeZoneInformation(&mut info) };
    let bias = info.bias + if r == 2 { info.daylight_bias } else { info.standard_bias };
    -(i64::from(bias)) * 60
}

#[cfg(not(windows))]
fn local_offset_s() -> i64 {
    0
}

/// Fenêtre, mini-bouton ; les demandes sont traitées par [`App::skillmacro_frame`].
pub fn panel(ctx: &egui::Context, glue: &mut SkillMacroGlue, hud: &mut HudState, assets: &Assets, ui: &mut UiState) {
    for m in glue.messages.drain(..) {
        ui.push_chat(m);
    }
    if crate::hud::draw_macro_mini_button(ctx, hud, assets) {
        glue.toggle();
    }
    if !glue.show {
        return;
    }
    let profiles: Vec<String> = glue.file.profiles.iter().map(|p| p.name.clone()).collect();
    let modes: Vec<String> = MODE_NAMES.iter().map(|s| s.to_string()).collect();
    let p = glue.profile().clone();
    let configs: [&str; MACRO_ROWS] = std::array::from_fn(|k| p.configs.get(k).filter(|c| c.used).map_or("", |c| c.name.as_str()));
    let hotkey = match (glue.capture, glue.current.and_then(|c| p.hotkey(c))) {
        (Capture::Hotkey, _) => "Press a key...".to_string(),
        (_, Some((kind, code))) => super::hotkey_glue::key_label(super::hotkey_glue::Key { kind, code }),
        _ => String::new(),
    };
    let cells = glue.cells();
    let running = glue.runner.active.then_some(glue.current).flatten();
    let (mut name_edit, mut profile_edit) = (std::mem::take(&mut glue.name_edit), std::mem::take(&mut glue.profile_edit));
    let view = MacroView {
        profiles: &profiles,
        profile: glue.file.active,
        profile_edit: &mut profile_edit,
        configs,
        selected: glue.current,
        running,
        name_edit: &mut name_edit,
        hotkey: &hotkey,
        modes: &modes,
        mode: glue.mode as usize,
        force_pvp: glue.force_pvp,
        cells: &cells,
        recording_keys: glue.capture == Capture::Keys,
    };
    let mut out = Vec::new();
    crate::hud::draw_skill_macro(ctx, hud, assets, view, &mut out);
    glue.name_edit = name_edit;
    glue.profile_edit = profile_edit;
    glue.pending.extend(out);
}

/// Jeu vu par la macro.
struct Host<'a> {
    app: &'a mut App,
}

impl MacroHost for Host<'_> {
    fn cast(&mut self, tid: i32, forced: bool) -> Cast {
        if self.app.skillmacro_cast(tid, forced) {
            Cast::Sent
        } else {
            Cast::Refused
        }
    }

    fn use_item(&mut self, item: i32) -> Option<u64> {
        self.app.skillmacro_use_item(item)
    }

    fn press(&mut self, vk: u32, vk_mod: u32) -> bool {
        self.app.skillmacro_press(vk, vk_mod)
    }
}

impl App {
    /// Fichier du personnage, demandes de la fenêtre, Hold, arrêt à la mort, tick.
    pub(super) fn skillmacro_frame(&mut self) {
        // Onglet « Macros » du commutateur d'équipement.
        if std::mem::take(&mut self.itemset.open_macros) && !self.skillmacro.show {
            self.skillmacro.toggle();
        }
        let owner = self.player.as_ref().filter(|p| p.cid != 0 && !p.name.is_empty()).map(|p| p.name.clone());
        if let Some(name) = owner.filter(|n| self.skillmacro.owner.as_deref() != Some(n.as_str())) {
            let path = file_name(&name).map(|f| ini_dir(self.config.game_dir.as_deref(), &self.config.saved_dir).join(f));
            let glue = &mut self.skillmacro;
            glue.runner.set_active(false, false);
            glue.file = path.as_ref().and_then(|p| std::fs::read(p).ok()).map(|b| decode_file(&b)).unwrap_or_default();
            glue.path = path;
            glue.owner = Some(name);
            glue.restore();
        }
        if self.skillmacro.owner.is_none() {
            return;
        }
        for req in std::mem::take(&mut self.skillmacro.pending) {
            self.skillmacro_apply(req);
        }
        let dead = self.hud.stats.hp == Some(0);
        let mods = self.addon_glue.modifiers;
        let glue = &mut self.skillmacro;
        if dead && !glue.was_dead && glue.runner.active {
            glue.stop(Some("Skill Macro stopped (you died)."));
        }
        glue.was_dead = dead;
        let held = glue.hold_key_down(mods);
        glue.hold_frame(held, dead);
        let now = glue.now();
        if dead || !glue.runner.due(now) {
            return;
        }
        let slots = glue.work;
        let mut runner = std::mem::take(&mut glue.runner);
        let end = runner.tick(&slots, now, mods.control_key(), &mut Host { app: self });
        let glue = &mut self.skillmacro;
        glue.runner = runner;
        if end == Some(RunEnd::RunOnceComplete) {
            glue.say("Skill Macro: run-once complete.");
        }
    }

    /// Compétence d'un emplacement (`FUN_140673cc0`) : même chemin que la barre rapide (`skills_try_cast`), sur la
    /// cible choisie, en attaque forcée si demandé (`FUN_14069a0c0`) ; refus local : case suivante.
    fn skillmacro_cast(&mut self, tid: i32, forced: bool) -> bool {
        // `FUN_140668540` : compétence connue et rechargée, sinon sautée.
        if !self.skills_ready(tid) || !self.skills_try_cast(tid, forced) {
            return false;
        }
        self.skillmacro.log(&format!("FIRE skill {tid}{}", if forced { " force" } else { "" }));
        true
    }

    /// Objet d'un emplacement (`FUN_140673ac0`) : par identifiant, sinon le premier du même modèle.
    fn skillmacro_use_item(&mut self, item: i32) -> Option<u64> {
        let tid = self.items.get(&item).and_then(|i| i.template_id);
        let iid = match self.items.get(&item) {
            Some(i) if i.status == Some(2) => Some(item),
            _ => tid.and_then(|t| self.items.values().filter(|i| i.template_id == Some(t) && i.status == Some(2)).min_by_key(|i| i.id).map(|i| i.id)),
        }?;
        let tid = self.items.get(&iid).and_then(|i| i.template_id)?;
        if self.morph_refuses_item(tid) || self.consumables_intercepts(iid) {
            return None;
        }
        let net = self.net.as_ref()?;
        net.send(archrust_netclient::Command::Item(archrust_netclient::items::ItemCommand::Use(iid)));
        let assets = self.assets.clone();
        Some(self.consumables.item_row(&assets, tid).use_interval_ms)
    }

    /// Touche simulée (`FUN_140672ba0`) : passée à la table des touches avec son modificateur ; Tab est appuyé
    /// d'abord (« Target Nearest »).
    fn skillmacro_press(&mut self, vk: u32, vk_mod: u32) -> bool {
        let Some(code) = code_of_vk(vk) else { return false };
        let saved = self.addon_glue.modifiers;
        if vk_mod == VK_TAB {
            self.addon_glue.modifiers = ModifiersState::empty();
            self.hotkey_key(KeyCode::Tab, true, false);
            self.hotkey_key(KeyCode::Tab, false, false);
        }
        self.addon_glue.modifiers = match vk_mod {
            VK_SHIFT => ModifiersState::SHIFT,
            VK_CONTROL => ModifiersState::CONTROL,
            VK_MENU => ModifiersState::ALT,
            _ => ModifiersState::empty(),
        };
        let used = self.hotkey_key(code, true, false);
        self.hotkey_key(code, false, false);
        self.addon_glue.modifiers = saved;
        self.skillmacro.log(&format!("FIRE key {}", key_text(vk, vk_mod)));
        used
    }

    /// Demande de la fenêtre.
    fn skillmacro_apply(&mut self, req: MacroUi) {
        let glue = &mut self.skillmacro;
        match req {
            MacroUi::Close => {
                glue.close_windows();
            }
            MacroUi::Switch => {
                glue.close_windows();
                self.itemset.show = true;
            }
            MacroUi::SelectProfile(i) => {
                if i < PROFILES && i != glue.file.active {
                    glue.stop(None);
                    glue.save();
                    glue.file.active = i;
                    glue.restore();
                    glue.save();
                }
            }
            MacroUi::Rename => {
                let name = glue.profile_edit.trim().to_string();
                if name.is_empty() {
                    glue.say("Profile name cannot be empty.");
                } else {
                    glue.profile_mut().name = name.chars().take(NAME_SIZE - 1).collect();
                    glue.save();
                }
            }
            MacroUi::SelectConfig(k) => {
                if k < CONFIGS && glue.profile().configs[k].used {
                    glue.stop(None);
                    glue.capture = Capture::None;
                    glue.load_config(k);
                    glue.sync_edits();
                    let name = glue.profile().configs[k].name.clone();
                    glue.say(format!("Configuration loaded: {name}"));
                    glue.save();
                }
            }
            MacroUi::SetHotkey => {
                if glue.current.is_none() {
                    glue.say("Save the macro first.");
                } else {
                    glue.stop(None);
                    glue.capture = Capture::Hotkey;
                    glue.say("Press the hotkey now (Esc cancels, Delete unbinds)...");
                }
            }
            MacroUi::RecordKeys => {
                if glue.capture == Capture::Keys {
                    glue.capture = Capture::None;
                    glue.save_current();
                    glue.say("Key recording stopped.");
                } else if glue.current.is_none() {
                    glue.say("Save the macro first.");
                } else {
                    glue.stop(None);
                    glue.capture = Capture::Keys;
                    glue.rec_mods.clear();
                    glue.say("Key recording started... Click REC KEYS again to stop.");
                }
            }
            MacroUi::Mode(m) => {
                if m < MODE_NAMES.len() {
                    glue.stop(None);
                    glue.mode = m as u32;
                    glue.save_current();
                }
            }
            MacroUi::Save => {
                let typed = glue.name_edit.trim().to_string();
                let name = if typed.is_empty() { glue.current.map(|k| glue.profile().configs[k].name.clone()).unwrap_or_else(|| glue.new_name()) } else { typed };
                // Même nom, sinon la courante, sinon la première libre.
                let p = glue.profile();
                let target = p.configs.iter().position(|c| c.used && c.name == name).or(glue.current).or_else(|| p.configs.iter().position(|c| !c.used));
                match target {
                    Some(k) => {
                        glue.store_config(k, &name);
                        glue.sync_edits();
                        glue.say(format!("Configuration saved: {name}"));
                    }
                    None => glue.say("Maximum number of configurations reached."),
                }
            }
            MacroUi::Delete => {
                if let Some(k) = glue.current.take() {
                    glue.stop(None);
                    let p = glue.profile_mut();
                    p.configs[k] = MacroConfig::default();
                    p.hotkey_kind[k] = 0;
                    p.hotkey_code[k] = 0;
                    p.force_pvp[k] = 0;
                    match glue.profile().configs.iter().position(|c| c.used) {
                        Some(first) => glue.load_config(first),
                        None => glue.work = [MacroSlot::default(); SLOTS],
                    }
                    glue.sync_edits();
                    glue.save();
                }
            }
            MacroUi::Add => match glue.profile().configs.iter().position(|c| !c.used) {
                Some(k) => {
                    let name = glue.new_name();
                    glue.stop(None);
                    glue.store_config(k, &name);
                    glue.sync_edits();
                }
                None => glue.say("Maximum number of configurations reached."),
            },
            MacroUi::ForcePvP => {
                glue.force_pvp = !glue.force_pvp;
                glue.save_current();
            }
            MacroUi::ClearKeys => {
                glue.stop(None);
                glue.work = [MacroSlot::default(); SLOTS];
                glue.save_current();
                glue.say("Macro keys cleared.");
            }
            MacroUi::Reset => {
                glue.stop(None);
                glue.work = [MacroSlot::default(); SLOTS];
                glue.mode = mode::TOGGLE;
                glue.force_pvp = false;
                if let Some(k) = glue.current {
                    let p = glue.profile_mut();
                    p.hotkey_kind[k] = 0;
                    p.hotkey_code[k] = 0;
                    glue.store_config(k, "New Macro");
                    glue.sync_edits();
                }
                glue.say("Macro reset to defaults.");
            }
            MacroUi::DropSkill { pos, tid } => self.skillmacro_add_skill(pos, tid),
            MacroUi::DropSlot { pos, slot } => match self.skills_slot(slot) {
                Some(crate::hud::Shortcut::Skill(tid)) => self.skillmacro_add_skill(pos, tid),
                Some(crate::hud::Shortcut::Item(tid)) => {
                    let iid = self.items.values().filter(|i| i.template_id == Some(tid) && i.status == Some(2)).min_by_key(|i| i.id).map(|i| i.id);
                    if let Some(iid) = iid {
                        self.skillmacro_add_item(pos, iid, tid);
                    }
                }
                Some(crate::hud::Shortcut::Social(_)) | None => {}
            },
            MacroUi::DropItem { pos, iid, tid } => self.skillmacro_add_item(pos, iid, tid),
            MacroUi::Move { from, to } => {
                if from < SLOTS && to < SLOTS {
                    glue.work.swap(from, to);
                }
            }
            MacroUi::Remove(pos) => glue.clear_slot(pos),
        }
    }

    /// `FUN_140664150` : compétence connue du personnage.
    fn skillmacro_add_skill(&mut self, pos: usize, tid: i32) {
        if pos >= SLOTS || self.skills_id_of(tid).is_none() {
            return;
        }
        self.skillmacro.work[pos] = MacroSlot { kind: slot_kind::SKILL, tid, ..Default::default() };
    }

    /// `FUN_140663cc0` : objet du personnage, consommable (`ItemType` 1).
    fn skillmacro_add_item(&mut self, pos: usize, iid: i32, tid: i32) {
        if pos >= SLOTS || !self.items.contains_key(&iid) {
            return;
        }
        let assets = self.assets.clone();
        if self.consumables.item_row(&assets, tid).item_type != 1 {
            self.skillmacro.say("Only consumable items can be added to a macro.");
            return;
        }
        self.skillmacro.work[pos] = MacroSlot { kind: slot_kind::ITEM, item: iid, tid, ..Default::default() };
    }

    /// Touche du clavier : saisie du raccourci ou des touches, Ctrl+M, Ctrl+Maj+M, raccourcis des configs.
    /// Rend `true` si la touche a servi.
    pub(super) fn skillmacro_key(&mut self, code: KeyCode, down: bool, repeat: bool) -> bool {
        let Some(dik) = super::hotkey_glue::dik_of(code) else { return false };
        let mods = self.addon_glue.modifiers;
        let glue = &mut self.skillmacro;
        glue.held.insert(dik, down);
        let vk = vk_of(code);
        if glue.capture == Capture::Keys {
            if let Some(v) = vk.filter(|v| matches!(*v, VK_TAB | VK_SHIFT | VK_CONTROL | VK_MENU)) {
                glue.rec_mods.retain(|m| *m != v);
                if down {
                    glue.rec_mods.push(v);
                }
                return v == VK_TAB;
            }
            if down && !repeat {
                if let Some(v) = vk {
                    glue.record_key(v);
                    return true;
                }
            }
            return false;
        }
        if glue.capture == Capture::Hotkey {
            if !down || repeat || matches!(code, KeyCode::ShiftLeft | KeyCode::ShiftRight | KeyCode::ControlLeft | KeyCode::ControlRight | KeyCode::AltLeft | KeyCode::AltRight) {
                return true;
            }
            glue.capture = Capture::None;
            let Some(k) = glue.current else { return true };
            match code {
                KeyCode::Escape => glue.say("Hotkey capture cancelled."),
                KeyCode::Delete => {
                    let p = glue.profile_mut();
                    p.hotkey_kind[k] = 0;
                    p.hotkey_code[k] = 0;
                    glue.save();
                    glue.say("Hotkey unbound. Macro stays saved.");
                }
                _ => {
                    let kind = super::hotkey_glue::kind_of(mods);
                    let taken = (0..CONFIGS).any(|o| o != k && glue.profile().configs[o].used && glue.profile().hotkey(o) == Some((kind, dik)));
                    if taken {
                        glue.say("This hotkey is already bound to another macro.");
                    } else {
                        let p = glue.profile_mut();
                        p.hotkey_kind[k] = u32::from(kind);
                        p.hotkey_code[k] = u32::from(dik);
                        glue.save();
                        let label = super::hotkey_glue::key_label(super::hotkey_glue::Key { kind, code: dik });
                        glue.say(format!("Hotkey set: {label}"));
                    }
                }
            }
            return true;
        }
        if !down || repeat || self.phase != super::Phase::InWorld || glue.owner.is_none() {
            return false;
        }
        let kind = super::hotkey_glue::kind_of(mods);
        // Ctrl+M : fenêtre (`Hotkey=2:50`) ; Ctrl+Maj+M : « Toggle Skill Macro ».
        if dik == DIK_M && kind == super::hotkey_glue::kind::CTRL {
            glue.toggle();
            return true;
        }
        let config = (0..CONFIGS).find(|&k| glue.profile().configs[k].used && glue.profile().hotkey(k) == Some((kind, dik)));
        if let Some(k) = config {
            let now = glue.now();
            glue.trigger(k, now);
            return true;
        }
        if dik == DIK_M && kind == super::hotkey_glue::kind::CTRL_SHIFT {
            glue.toggle_macro();
            return true;
        }
        false
    }

    /// `macrolog` : journal de trace ; `macromode` : cadence CLASSIC / SMART (sauvegardée).
    pub(super) fn skillmacro_slash(&mut self, cmd: &str) -> bool {
        let glue = &mut self.skillmacro;
        match cmd.trim_start_matches('/') {
            "macrolog" => {
                glue.trace = !glue.trace;
                let text = if glue.trace { "Macro trace ON -> LOG\\Macro\\SkillMacroTrace-<date>.txt" } else { "Macro trace OFF" };
                glue.messages.push(text.into());
                glue.log("trace ON");
            }
            "macromode" => {
                glue.file.pacing = 1 - glue.file.pacing.min(1);
                let text = if glue.file.pacing == 1 { "Macro pacing: SMART (confirmed casting, ping-compensated (beta))" } else { "Macro pacing: CLASSIC" };
                glue.messages.push(text.into());
                glue.save();
            }
            _ => return false,
        }
        true
    }

    /// Connexion au monde perdue : macro arrêtée, fichier relu à la prochaine entrée.
    pub(super) fn skillmacro_reset(&mut self) {
        let glue = &mut self.skillmacro;
        if glue.owner.is_some() {
            glue.save();
        }
        let show = glue.show;
        self.skillmacro = SkillMacroGlue { show, ..Default::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fichier_version_9() {
        let mut f = MacroFile::default();
        let p = &mut f.profiles[1];
        p.name = "PvP".into();
        p.current = 2;
        p.mode = mode::HOLD;
        p.configs[2].name = "Combo".into();
        p.configs[2].used = true;
        p.configs[2].mode = mode::HOLD;
        p.configs[2].slots[0] = MacroSlot { kind: slot_kind::SKILL, tid: 1234, ..Default::default() };
        p.configs[2].slots[1] = MacroSlot { kind: slot_kind::ITEM, item: 77, ..Default::default() };
        p.configs[2].slots[49] = MacroSlot { kind: slot_kind::KEY, vk: 0x33, vk_mod: VK_TAB, ..Default::default() };
        p.hotkey_kind[2] = 2;
        p.hotkey_code[2] = 59;
        p.force_pvp[2] = 1;
        f.active = 1;
        f.pacing = 1;
        let bytes = encode_file(&f);
        assert_eq!(bytes.len(), 12 + 5 * 0x2940 + 4);
        assert_eq!(&bytes[..12], &[9, 0, 0, 0, 5, 0, 0, 0, 1, 0, 0, 0]);
        // Offsets du profil 1 : config 2, TID de la case 0 ; config courante ; raccourcis ; ForcePvP ; cadence.
        let p1 = 12 + 0x2940;
        let c2 = p1 + 0x20 + 2 * 0x410;
        assert_eq!(&bytes[c2..c2 + 6], b"Combo\0");
        assert_eq!(u32_at(&bytes, c2 + 0x20), 1234);
        assert_eq!(u32_at(&bytes, c2 + 0xe8), 1);
        assert_eq!(u32_at(&bytes, c2 + 0xec), 1);
        assert_eq!(u32_at(&bytes, c2 + 0xf0 + 4), 77);
        assert_eq!(u32_at(&bytes, c2 + 0x1b8 + 4), 2);
        assert_eq!(u32_at(&bytes, c2 + 0x280 + 49 * 4), 0x33);
        assert_eq!(u32_at(&bytes, c2 + 0x348 + 49 * 4), 9);
        assert_eq!(u32_at(&bytes, p1 + 0x28c0), 2);
        assert_eq!(u32_at(&bytes, p1 + 0x28c4), 1);
        assert_eq!(u32_at(&bytes, p1 + 0x28c8 + 8), 2);
        assert_eq!(u32_at(&bytes, p1 + 0x28f0 + 8), 59);
        assert_eq!(u32_at(&bytes, p1 + 0x2918 + 8), 1);
        assert_eq!(u32_at(&bytes, 12 + 5 * 0x2940), 1);
        // Profil vide : config courante -1.
        assert_eq!(u32_at(&bytes, 12 + 0x28c0), u32::MAX);
        assert_eq!(decode_file(&bytes), f);
        // Autre version : défauts.
        let d = decode_file(&[8, 0, 0, 0]);
        assert_eq!(d, MacroFile::default());
        assert_eq!((d.profiles[0].name.as_str(), d.profiles[4].name.as_str()), ("Default", "Profile 5"));
    }

    #[test]
    fn type_zero_avec_tid_est_une_competence() {
        let mut f = MacroFile::default();
        f.profiles[0].configs[0].used = true;
        f.profiles[0].configs[0].slots[3] = MacroSlot { kind: 0, tid: 55, ..Default::default() };
        let back = decode_file(&encode_file(&f));
        assert_eq!(back.profiles[0].configs[0].slots[3].kind, slot_kind::SKILL);
    }

    #[test]
    fn nom_de_fichier() {
        assert_eq!(file_name("Gm_Test 1!").as_deref(), Some("SkillMacro_Gm_Test_201_21.dat"));
        assert_eq!(file_name("Héros").as_deref(), Some("SkillMacro_H_C3_A9ros.dat"));
        assert_eq!(file_name(""), None);
    }

    #[test]
    fn touches_enregistrables_et_icones() {
        assert!(recordable(0x30, 0) && recordable(0x33, 0) && recordable(0xbd, VK_SHIFT) && recordable(0x6a, 0));
        assert!(!recordable(0x31, 0) && !recordable(0x32, VK_CONTROL));
        assert!(recordable(0x31, VK_TAB) && recordable(0x35, VK_TAB) && !recordable(0x36, VK_TAB));
        assert_eq!(key_icon(0x33, VK_TAB).as_deref(), Some("t3icon.png"));
        assert_eq!(key_icon(0xbd, 0).as_deref(), Some("dashicon.png"));
        assert_eq!(key_icon(0x6a, VK_MENU).as_deref(), Some("aequalicon.png"));
        assert_eq!(key_text(0xbb, VK_CONTROL), "Ctrl+=");
    }

    /// Jeu factice : compétences prêtes, objets, touches ; journal des actions.
    #[derive(Default)]
    struct Fake {
        ready: Vec<i32>,
        items: Vec<i32>,
        log: Vec<String>,
    }

    impl MacroHost for Fake {
        fn cast(&mut self, tid: i32, forced: bool) -> Cast {
            if self.ready.contains(&tid) {
                self.log.push(format!("skill {tid}{}", if forced { " forcée" } else { "" }));
                Cast::Sent
            } else {
                Cast::Refused
            }
        }
        fn use_item(&mut self, item: i32) -> Option<u64> {
            self.items.contains(&item).then(|| {
                self.log.push(format!("item {item}"));
                1000
            })
        }
        fn press(&mut self, vk: u32, vk_mod: u32) -> bool {
            self.log.push(format!("key {}", key_text(vk, vk_mod)));
            true
        }
    }

    fn slots(list: &[(usize, MacroSlot)]) -> [MacroSlot; SLOTS] {
        let mut s = [MacroSlot::default(); SLOTS];
        for (i, v) in list {
            s[*i] = *v;
        }
        s
    }

    fn skill(tid: i32) -> MacroSlot {
        MacroSlot { kind: slot_kind::SKILL, tid, ..Default::default() }
    }

    #[test]
    fn deroule_circulaire_et_recharges_sautees() {
        let s = slots(&[(2, skill(10)), (5, skill(20)), (9, MacroSlot { kind: slot_kind::ITEM, item: 7, ..Default::default() })]);
        let mut fake = Fake { ready: vec![10, 20], items: vec![7], ..Default::default() };
        let mut r = Runner::default();
        r.set_active(true, false);
        // Une action par tick, dans l'ordre de la grille.
        for now in [0, 25, 50] {
            assert!(r.due(now));
            r.tick(&s, now, false, &mut fake);
        }
        assert_eq!(fake.log, ["skill 10", "skill 20", "item 7"]);
        // Tout est sous plancher (250 ms après un envoi, 1000 ms après l'objet) : repos jusqu'au plus proche.
        fake.log.clear();
        assert!(r.due(75));
        r.tick(&s, 75, false, &mut fake);
        assert!(fake.log.is_empty());
        assert!(!r.due(200));
        // En boucle : 10 relancée, puis 20 en recharge sautée, objet encore bloqué, 10 à nouveau plus tard.
        assert!(r.due(250));
        r.tick(&s, 250, false, &mut fake);
        fake.ready = vec![10];
        assert!(r.due(300));
        r.tick(&s, 300, false, &mut fake);
        assert!(r.due(500));
        r.tick(&s, 500, false, &mut fake);
        assert_eq!(fake.log, ["skill 10", "skill 10"]);
        // Rien de prêt : repos de 250 ms au plus.
        fake.log.clear();
        fake.ready.clear();
        assert!(r.due(800));
        r.tick(&s, 800, false, &mut fake);
        assert!(fake.log.is_empty());
        assert!(!r.due(900));
        assert!(r.due(800 + REST_MS));
    }

    #[test]
    fn touches_espacees_et_force_pvp() {
        let key = |vk| MacroSlot { kind: slot_kind::KEY, vk, ..Default::default() };
        let s = slots(&[(0, key(0x33)), (1, key(0x34)), (2, skill(10))]);
        let mut fake = Fake { ready: vec![10], ..Default::default() };
        let mut r = Runner::default();
        r.set_active(true, true);
        r.tick(&s, 0, false, &mut fake);
        // 25 ms plus tard, l'anti-rafale de 50 ms retient la touche suivante.
        r.tick(&s, 25, false, &mut fake);
        r.tick(&s, 50, false, &mut fake);
        r.tick(&s, 75, false, &mut fake);
        // ForcePvP : Ctrl sur la première touche seulement, compétences toujours forcées.
        assert_eq!(fake.log, ["key Ctrl+3", "key 4", "skill 10 forcée"]);
    }

    #[test]
    fn passage_unique() {
        let s = slots(&[(0, skill(10)), (1, skill(20)), (4, skill(30))]);
        let mut fake = Fake { ready: vec![10, 30], ..Default::default() };
        let mut r = Runner::default();
        r.start_run_once(false);
        assert_eq!(r.tick(&s, 0, false, &mut fake), None);
        // 20 pas prête : sautée, 30 lancée dans le même tick.
        assert_eq!(r.tick(&s, 25, false, &mut fake), None);
        assert_eq!(r.tick(&s, 50, false, &mut fake), Some(RunEnd::RunOnceComplete));
        assert!(!r.active);
        assert_eq!(fake.log, ["skill 10", "skill 30"]);
    }

    #[test]
    fn raccourcis_toggle_hold() {
        let mut g = SkillMacroGlue::default();
        g.file.profiles[0].configs[3] = MacroConfig { name: "A".into(), used: true, mode: mode::TOGGLE, slots: slots(&[(0, skill(10))]) };
        g.file.profiles[0].configs[4] = MacroConfig { name: "B".into(), used: true, mode: mode::HOLD, slots: slots(&[(0, skill(20))]) };
        // Toggle : marche, anti-rebond, arrêt.
        g.trigger(3, 1000);
        assert!(g.runner.active && g.current == Some(3));
        g.trigger(3, 1100);
        assert!(g.runner.active);
        g.trigger(3, 1300);
        assert!(!g.runner.active);
        // Hold : marche à l'appui, arrêt après deux images sans la touche.
        g.trigger(4, 2000);
        assert!(g.runner.active && g.mode == mode::HOLD);
        g.hold_frame(true, false);
        g.hold_frame(false, false);
        assert!(g.runner.active);
        g.hold_frame(false, false);
        assert!(!g.runner.active);
        // Ctrl+Maj+M sans compétence : refus.
        g.load_config(3);
        g.work = [MacroSlot::default(); SLOTS];
        g.toggle_macro();
        assert!(!g.runner.active);
        assert_eq!(g.messages.last().map(String::as_str), Some("No skills configured. Add skills to the grid first."));
    }

    #[test]
    fn enregistrement_des_touches() {
        let mut g = SkillMacroGlue { capture: Capture::Keys, ..Default::default() };
        g.work[0] = skill(10);
        g.record_key(0x33);
        g.record_key(0x31);
        g.rec_mods.push(VK_TAB);
        g.record_key(0x31);
        assert_eq!(g.work[1], MacroSlot { kind: slot_kind::KEY, vk: 0x33, ..Default::default() });
        assert_eq!(g.work[2], MacroSlot { kind: slot_kind::KEY, vk: 0x31, vk_mod: VK_TAB, ..Default::default() });
        assert!(!g.work[3].occupied());
    }
}
