//! Polices d'egui du client : celles d'egui, la police des noms au-dessus des personnages et des
//! polices de secours pour les écritures chinoise, japonaise et coréenne.
//!
//! Les polices par défaut d'egui ne couvrent que l'alphabet latin : sans secours, les textes du
//! client en chinois (`ini_zh`), en japonais (`ini_ja`) ou en coréen (`ini_ko`), ceux du serveur et
//! les noms des langues dans les Options (简体中文, 日本語, 한국어) s'affichent en carrés vides. Les
//! secours passent après les polices d'egui : les textes latins ne changent pas.
//!
//! * Han et kana : `texture/notpacked/af2.grp` du client, FZCuYuan-M03, la police chinoise
//!   d'Archonia (jeu GBK : chinois simplifié, kanji et kana) ; à défaut (client absent ou fichier
//!   illisible), Microsoft YaHei de Windows.
//! * Hangeul, qu'af2.grp ne couvre pas : Malgun Gothic de Windows.
//! * Noms au-dessus des personnages ([`ID_FAMILY`], voir `app_boards.rs`) : Georgia de Windows
//!   (Archonia la demande à Windows par son nom), puis les polices d'egui et les secours.

use crate::assets::Assets;
use ab_glyph::Font as _;
use egui::{FontData, FontDefinitions, FontFamily};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// Police chinoise d'Archonia (TrueType sous une extension `.grp`, voir `docs/FORMATS.md`).
pub const ARCHONIA_HAN_FONT: &str = "texture/notpacked/af2.grp";
/// Famille egui de la police des noms (police n° 0 d'AgcmFont) ; absente si Georgia manque.
pub const ID_FAMILY: &str = "archonia-id";
/// Fichier de Windows de la police des noms (`boards::ID_FONT`).
const ID_FONT_FILE: &str = "georgia.ttf";

/// Provenance d'une police.
#[derive(Clone, Copy)]
enum Source {
    /// Fichier du client (packs, patchs, disque).
    Client(&'static str),
    /// Fichier de `%WINDIR%\Fonts`.
    Windows(&'static str),
}

/// Écritures couvertes par les secours : nom, caractère témoin, sources par ordre de préférence.
const SCRIPTS: [(&str, char, &[Source]); 2] = [
    ("han", '中', &[Source::Client(ARCHONIA_HAN_FONT), Source::Windows("msyh.ttc")]),
    ("hangeul", '한', &[Source::Windows("malgun.ttf")]),
];

/// Polices chargées une fois pour toutes.
struct Loaded {
    /// Police des noms.
    id: Option<Arc<FontData>>,
    /// Secours : nom egui et données.
    fallbacks: Vec<(String, Arc<FontData>)>,
}

static LOADED: OnceLock<Loaded> = OnceLock::new();

/// Charge les polices (au premier appel) et les installe dans `ctx`.
pub fn install(ctx: &egui::Context, assets: &Assets) {
    LOADED.get_or_init(|| load(assets));
    ctx.set_fonts(definitions());
}

/// Polices par défaut d'egui, secours et famille des noms chargés par [`install`] (les polices
/// d'egui seules tant qu'[`install`] n'a pas été appelé). À utiliser à la place de
/// `FontDefinitions::default()` avant tout `set_fonts`, qui remplace toutes les polices.
pub fn definitions() -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let Some(loaded) = LOADED.get() else { return defs };
    for (name, data) in &loaded.fallbacks {
        defs.font_data.insert(name.clone(), data.clone());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            defs.families.entry(family).or_default().push(name.clone());
        }
    }
    if let Some(id) = &loaded.id {
        defs.font_data.insert(ID_FAMILY.into(), id.clone());
        let mut family = vec![ID_FAMILY.to_string()];
        family.extend(defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default());
        defs.families.insert(FontFamily::Name(ID_FAMILY.into()), family);
    }
    defs
}

fn load(assets: &Assets) -> Loaded {
    let windows_fonts = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| "C:\\Windows".into())
        .join("Fonts");
    let read = |source: Source, probe: char| -> anyhow::Result<Vec<u8>> {
        let bytes = match source {
            Source::Client(path) => assets.read_file(path)?,
            Source::Windows(file) => std::fs::read(windows_fonts.join(file))?,
        };
        check(bytes, probe)
    };
    let file = |source: Source| match source {
        Source::Client(f) | Source::Windows(f) => f,
    };
    let id = match read(Source::Windows(ID_FONT_FILE), 'A') {
        Ok(bytes) => Some(Arc::new(FontData::from_owned(bytes))),
        Err(e) => {
            log::warn!("panneaux : police {} inutilisable ({e:#}), police par défaut", crate::boards::ID_FONT);
            None
        }
    };
    let mut fallbacks = Vec::new();
    for (script, probe, sources) in SCRIPTS {
        let found = sources.iter().find_map(|&source| match read(source, probe) {
            Ok(bytes) => Some((file(source), bytes)),
            Err(e) => {
                log::warn!("police de secours {script} : {} inutilisable ({e:#})", file(source));
                None
            }
        });
        match found {
            Some((name, bytes)) => {
                log::info!("police de secours {script} : {name}");
                fallbacks.push((format!("cjk:{script}:{name}"), Arc::new(FontData::from_owned(bytes))));
            }
            None => log::warn!("aucune police de secours {script} : ces caractères s'afficheront en carrés"),
        }
    }
    Loaded { id, fallbacks }
}

/// Garde une police qu'epaint saura lire (il panique sinon) et qui dessine `probe`.
fn check(bytes: Vec<u8>, probe: char) -> anyhow::Result<Vec<u8>> {
    let font = ab_glyph::FontRef::try_from_slice_and_index(&bytes, 0)?;
    let units = font.units_per_em().unwrap_or(0.0);
    anyhow::ensure!((16.0..=16384.0).contains(&units), "unités par em hors bornes ({units})");
    anyhow::ensure!(font.glyph_id(probe).0 != 0, "pas de glyphe pour « {probe} »");
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_fonts() {
        assert!(check(b"pas une police".to_vec(), '中').is_err());
    }

    /// La police chinoise d'Archonia passe le contrôle (avec les données du client,
    /// `ARCHRUST_GAME_DIR`).
    #[test]
    fn archonia_han_font_is_usable() {
        let Some(dir) = std::env::var_os("ARCHRUST_GAME_DIR") else { return };
        let assets = Assets::with_defaults(Some(dir.into()));
        let bytes = assets.read_file(ARCHONIA_HAN_FONT).expect("af2.grp");
        for probe in "简体中文日本語あア々ー".chars() {
            check(bytes.clone(), probe).unwrap_or_else(|e| panic!("{probe} : {e:#}"));
        }
    }

    /// Noms des langues, titre et rappels des Options dessinables, y compris dans la police des
    /// noms (polices du poste ; ignoré s'il en manque).
    #[test]
    fn language_texts_are_drawable() {
        let dir = std::env::var_os("ARCHRUST_GAME_DIR").map(PathBuf::from);
        let loaded = LOADED.get_or_init(|| load(&Assets::with_defaults(dir)));
        if loaded.fallbacks.len() < SCRIPTS.len() || loaded.id.is_none() {
            eprintln!("polices absentes sur ce poste, test ignoré");
            return;
        }
        let ctx = egui::Context::default();
        ctx.set_fonts(definitions());
        let _ = ctx.run(Default::default(), |_| {});
        let mut texts: Vec<&str> = vec![crate::ui::LANGUAGE_HEADING, crate::ui::language_restart_hint(None)];
        for (code, name) in crate::ui::LANGUAGES {
            texts.push(name);
            texts.push(crate::ui::language_restart_hint(Some(code)));
        }
        let fonts = [egui::FontId::proportional(12.0), egui::FontId::new(11.0, FontFamily::Name(ID_FAMILY.into()))];
        ctx.fonts(|f| {
            for font in &fonts {
                for text in &texts {
                    let missing: String = text.chars().filter(|c| !c.is_whitespace() && !f.has_glyph(font, *c)).collect();
                    assert!(missing.is_empty(), "« {text} » ({:?}) : pas de glyphe pour {missing:?}", font.family);
                }
            }
        });
    }

    #[test]
    fn definitions_keep_egui_fonts_first() {
        let defs = definitions();
        let default = FontDefinitions::default();
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let ours = &defs.families[&family];
            let theirs = &default.families[&family];
            assert_eq!(&ours[..theirs.len()], &theirs[..]);
        }
    }
}
