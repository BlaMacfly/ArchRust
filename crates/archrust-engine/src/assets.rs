//! Gestionnaire de ressources : données du serveur, patchs HD d'ArchRust, puis système de fichiers
//! virtuel du client.
//!
//! Ordre de résolution d'une ressource :
//! 0. pour les tables (`ini/…`, `ini_<langue>/…`), le dossier des données du serveur
//!    ([`crate::server_data`], `server-data/`), qu'aucun pack ne peut désactiver ni recouvrir ;
//! 1. un patch actif (`archrust-patch`, dont `free-assets/`) qui la fournit ;
//! 2. le système de fichiers virtuel du client, reproduit d'après Archonia.exe (voir [`Assets::open`]).
//!
//! Logique du client reprise ici (relevée avec REA/Ghidra, sha256 e9c7609b…) :
//! * au démarrage, chaque dossier contenant un `Reference.Dat` devient un pack, indexé par son
//!   chemin relatif en minuscules (`character`, `texture\character\high`…) ;
//! * ouvrir `dossier\fichier` : si un pack existe pour `dossier`, seule son entrée `fichier` compte
//!   (pas de repli sur le disque) ; sinon le fichier en clair est lu sur le disque ;
//! * en cas d'échec, les chargeurs de modèles réessaient dans le pack de surcharge `etc` sous le nom
//!   complet `dossier\fichier` ; ce qui vient de `etc` est chiffré AES-GCM (seconde clé) ;
//! * un modèle `X.ecl` est d'abord cherché sous la forme `X.glb` dans le même dossier ;
//! * une texture est cherchée, sous le nom `<nom>.tx1`, dans les dossiers de l'ordre officiel
//!   (effets, interface, personnages, objets, monde, compétences, objets d'inventaire, divers,
//!   minicarte, non empaquetés…), avec les sous-dossiers `high`/`medium`/`low` choisis par
//!   `TexCharacter`, `TexObject`, `TexEffect`, `TexWorld` de `ini/COption.ini`.
//!
//! Les modèles glTF/GLB (patchs `[[models]]` ou `.glb` natifs du client) sont analysés une fois
//! ([`Assets::patched_model`]) puis téléversés par `scene::patched_model_meshes`.

use crate::gltf_model::GltfModel;
use anyhow::{anyhow, Context, Result};
use archrust_crypto::{capi_crypt, decrypt_overlay_entry, KEY_TEXTURE};
use archrust_data::ini::{CodePage, IniTable};
use archrust_data::magpack::MagPack;
use archrust_data::pack::PackIndex;
use archrust_data::{
    ean::EanFile,
    rw::{Clump, TextureDictionary},
};
use archrust_patch::{PatchStack, Resolved, ResourceKind};
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

/// Image RGBA8 décodée.
#[derive(Debug, Clone)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    /// Facteur d'échelle UV demandé par un patch (1 = inchangé).
    pub uv_scale: f32,
    pub from_patch: Option<String>,
}

struct Pack {
    index: PackIndex,
    data: Mutex<File>,
}

/// Modèle glTF fourni par un patch (`[[models]]`), analysé côté CPU et mis en cache.
#[derive(Debug)]
pub struct PatchedModel {
    pub model: GltfModel,
    pub patch_id: String,
    pub file: String,
    /// Facteur d'échelle du manifeste (glTF en mètres → unités ArchLord).
    pub scale: f32,
}

impl PatchedModel {
    /// Préfixe des noms de textures GPU de ce modèle (uniques par patch et fichier).
    pub fn texture_prefix(&self) -> String {
        format!("gltf:{}:{}", self.patch_id, self.file).to_ascii_lowercase()
    }
}

/// Groupes de textures empaquetés du client (outils d'inspection). Le chargeur, lui, suit
/// [`texture_search_path`], l'ordre exact du client.
pub const TEXTURE_GROUPS: &[&str] = &[
    "character",
    "object",
    "world",
    "item",
    "effect",
    "skill",
    "ui",
    "etc",
];

/// Dossier du pack de surcharge chiffré (racine `packed_client`).
pub const OVERLAY_DIR: &str = "etc";

/// Qualité d'une famille de textures (`TexCharacter`… de `COption.ini`, `[Patch_Option]`).
/// Valeurs du client : 0 = dossier de base, 1 = `High\`, 2 = `Medium\`, 3 = `Low\`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    #[default]
    Base,
    High,
    Medium,
    Low,
}

impl Quality {
    pub fn from_option(v: i64) -> Quality {
        match v {
            1 => Quality::High,
            2 => Quality::Medium,
            3 => Quality::Low,
            _ => Quality::Base,
        }
    }
    /// Sous-dossier ajouté au dossier de la famille (`""`, `"\\high"`…), en minuscules.
    pub fn suffix(self) -> &'static str {
        match self {
            Quality::Base => "",
            Quality::High => "\\high",
            Quality::Medium => "\\medium",
            Quality::Low => "\\low",
        }
    }
}

/// Qualités par famille, comme les quatre réglages du client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextureQuality {
    pub character: Quality,
    pub object: Quality,
    pub effect: Quality,
    pub world: Quality,
}

impl TextureQuality {
    /// Lit `[Patch_Option]` de `ini/COption.ini` (fichier en clair). Absent ou illisible : base.
    pub fn from_coption(text: &str) -> TextureQuality {
        let table = IniTable::parse(text);
        let get = |k: &str| {
            table
                .section("Patch_Option")
                .and_then(|s| s.get_i64(k))
                .map(Quality::from_option)
                .unwrap_or_default()
        };
        TextureQuality {
            character: get("TexCharacter"),
            object: get("TexObject"),
            effect: get("TexEffect"),
            world: get("TexWorld"),
        }
    }
}

/// Chemin de recherche des textures du client (`RwImageSetPath`), dans l'ordre exact
/// d'Archonia.exe : `Texture\Effect\<q>;Texture\UI\;Texture\Character\<q>;Texture\Object\<q>;
/// Texture\World\<q>;Texture\SKILL\;Texture\Item\;Texture\Etc\;Texture\Minimap\;
/// Texture\NotPacked\;Texture\AmbOccl\;Map\Temp\Rough\` (dossiers en minuscules, sans `\` final).
pub fn texture_search_path(q: &TextureQuality) -> Vec<String> {
    vec![
        format!("texture\\effect{}", q.effect.suffix()),
        "texture\\ui".into(),
        format!("texture\\character{}", q.character.suffix()),
        format!("texture\\object{}", q.object.suffix()),
        format!("texture\\world{}", q.world.suffix()),
        "texture\\skill".into(),
        "texture\\item".into(),
        "texture\\etc".into(),
        "texture\\minimap".into(),
        "texture\\notpacked".into(),
        "texture\\amboccl".into(),
        "map\\temp\\rough".into(),
    ]
}

/// Normalise un chemin du client : séparateurs `\`, minuscules, sans `.\` ni `\` en tête.
pub fn normalize_client_path(path: &str) -> String {
    let p = path.replace('/', "\\").to_ascii_lowercase();
    let p = p.trim_start_matches(".\\").trim_start_matches('\\');
    p.to_string()
}

/// Sépare `dossier\fichier` ; un chemin sans dossier appartient au pack `root`.
pub fn split_client_path(path: &str) -> (String, String) {
    let p = normalize_client_path(path);
    match p.rsplit_once('\\') {
        Some((d, f)) => (d.to_string(), f.to_string()),
        None => ("root".to_string(), p),
    }
}

/// Dossiers où ArchRust cherche le client ArchLord quand `--game` n'est pas donné, dans l'ordre.
pub const CLIENT_DIR_CANDIDATES: &[&str] = &[
    "assets-archonia/Game",
    "assets-archonia",
    "../client/ArchLord/Game",
];

/// Résout le dossier du client : le chemin explicite s'il est donné, sinon le dossier de
/// l'exécutable s'il ressemble à un dossier `Game` (présence de `character/` ou d'`ini/` :
/// `ArchRust.exe` posé à côté d'`Archonia.exe`), sinon le premier candidat qui y ressemble.
/// Ordre des packs actifs, dans le journal.
fn log_packs(patches: &PatchStack) {
    if !patches.is_empty() {
        log::info!(
            "packs : {}",
            patches
                .patches
                .iter()
                .map(|p| format!(
                    "{} ({}{}{})",
                    p.manifest.patch.id,
                    p.priority,
                    if p.official { ", officiel" } else { "" },
                    if p.enabled { "" } else { ", désactivé" }
                ))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
}

/// `None` = mode sans client.
pub fn find_client_dir(explicit: Option<&Path>) -> Option<PathBuf> {
    let looks_like_client = |p: &Path| p.join("character").is_dir() || p.join("ini").is_dir();
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    let beside_exe = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    beside_exe
        .into_iter()
        .chain(CLIENT_DIR_CANDIDATES.iter().map(PathBuf::from))
        .find(|p| looks_like_client(p))
}

pub struct Assets {
    /// Dossier `Game` du client, ou `None` en mode sans client (substituts et patchs seulement).
    pub game_dir: Option<PathBuf>,
    /// Pile des packs ; remplacée en cours de jeu par [`Assets::reload_packs`].
    patches: RwLock<PatchStack>,
    /// Dossiers de packs donnés à la création, relus par [`Assets::reload_packs`].
    patch_dirs: Vec<PathBuf>,
    /// Qualité des textures lue dans `ini/COption.ini` du client.
    pub quality: TextureQuality,
    /// Packs ouverts (ou absents : `None`), indexés par dossier normalisé.
    packs: Mutex<HashMap<String, Option<Arc<Pack>>>>,
    textures: Mutex<HashMap<String, Arc<RgbaImage>>>,
    clumps: Mutex<HashMap<String, Arc<Clump>>>,
    animations: Mutex<HashMap<String, Arc<EanFile>>>,
    tables: Mutex<HashMap<String, Arc<IniTable>>>,
    models: Mutex<HashMap<String, Arc<PatchedModel>>>,
    /// Jeux d'effets (`effect/ini/new/efffile_*.eff`), lus à la première demande.
    effect_sets: Mutex<Option<Arc<archrust_data::EffectSets>>>,
    /// `sysstr.txt` lu une fois : ses textes sont demandés à chaque image (infobulles de la barre, des arbres).
    sysstr: Mutex<Option<Arc<HashMap<u32, String>>>>,
    /// Tables de valeurs écrites par le serveur (`server-data/`), lues avant tout le reste.
    server_data: Option<crate::server_data::ServerData>,
}

impl Assets {
    /// `patch_dirs` : un dossier contenant `patch.toml` est chargé comme un patch (ex. `free-assets/`),
    /// un dossier d'assets (`assets/`, avec `textures/` et `sounds/`) comme des packs avec ou sans
    /// manifeste ([`archrust_patch::assets_dir`]), sinon comme un dossier de patchs (`patches/`). La
    /// pile reste triée par priorité.
    pub fn new(game_dir: Option<PathBuf>, patch_dirs: &[PathBuf]) -> Self {
        let patches = Self::load_packs(patch_dirs);
        log_packs(&patches);
        match &game_dir {
            Some(g) => log::info!("client : {}", g.display()),
            None => log::warn!("mode sans client : seules les ressources des patchs sont utilisées, le reste est remplacé par des substituts"),
        }
        let quality = game_dir
            .as_ref()
            .and_then(|g| std::fs::read(g.join("ini").join("COption.ini")).ok())
            .map(|b| {
                TextureQuality::from_coption(&archrust_data::ini::decode_text(
                    &b,
                    CodePage::Windows1252,
                ))
            })
            .unwrap_or_default();
        if game_dir.is_some() {
            log::info!("qualité des textures (COption.ini) : {quality:?}");
        }
        Self {
            game_dir,
            patches: RwLock::new(patches),
            patch_dirs: patch_dirs.to_vec(),
            quality,
            packs: Mutex::new(HashMap::new()),
            textures: Mutex::new(HashMap::new()),
            clumps: Mutex::new(HashMap::new()),
            animations: Mutex::new(HashMap::new()),
            tables: Mutex::new(HashMap::new()),
            models: Mutex::new(HashMap::new()),
            effect_sets: Mutex::new(None),
            sysstr: Mutex::new(None),
            server_data: None,
        }
    }

    /// Couche des données du serveur (`server-data/`, voir [`crate::server_data`]), avant toute lecture.
    /// `None` : les tables viennent des packs et du client.
    pub fn with_server_data(mut self, dir: Option<&Path>) -> Self {
        self.server_data = dir.map(crate::server_data::ServerData::open);
        match &self.server_data {
            Some(d) => log::info!(
                "données du serveur : {} ({}){}",
                d.dir.display(),
                d.summary(),
                d.fingerprint().map(|f| format!(", empreinte {f}")).unwrap_or_default()
            ),
            None => log::info!("pas de dossier {} : tables de valeurs des packs et du client", crate::server_data::DIR_NAME),
        }
        self.tables.lock().unwrap().clear();
        *self.sysstr.lock().unwrap() = None;
        self
    }

    /// Textes de `sysstr.txt` par numéro, relus à la première demande (`load`) puis gardés jusqu'au
    /// prochain rechargement des packs.
    pub fn sysstr_map(&self, load: impl FnOnce() -> HashMap<u32, String>) -> Arc<HashMap<u32, String>> {
        let mut slot = self.sysstr.lock().unwrap();
        slot.get_or_insert_with(|| Arc::new(load())).clone()
    }

    /// Données du serveur en service (`None` sans dossier).
    pub fn server_data(&self) -> Option<&crate::server_data::ServerData> {
        self.server_data.as_ref()
    }

    /// Fichier de la couche des données du serveur seulement (`None` s'il n'y est pas).
    fn from_server_data(&self, rel_path: &str) -> Option<Vec<u8>> {
        let data = self.server_data.as_ref()?;
        match data.read(rel_path) {
            Ok(Some(b)) => {
                log::debug!("{rel_path} fourni par les données du serveur");
                Some(b)
            }
            Ok(None) => None,
            Err(e) => {
                log::warn!("données du serveur : {rel_path} illisible ({e:#}), repli sur les packs et le client");
                None
            }
        }
    }

    /// Pile des packs des dossiers donnés (sans les préférences du joueur).
    fn load_packs(patch_dirs: &[PathBuf]) -> PatchStack {
        let mut patches = PatchStack::new();
        for dir in patch_dirs {
            let asset_folders = archrust_patch::ASSET_FOLDERS.iter().filter(|(sub, _)| dir.join(sub).is_dir()).count();
            if asset_folders > 0 && !dir.join("patch.toml").is_file() {
                for (sub, category) in archrust_patch::ASSET_FOLDERS {
                    for p in archrust_patch::load_asset_dir(&dir.join(sub), category) {
                        patches.push(p);
                    }
                }
            } else if dir.join("patch.toml").is_file() {
                match PatchStack::load_one(dir) {
                    Ok(mut p) => {
                        for problem in &p.problems {
                            log::warn!("patch {} : {problem}", p.manifest.patch.id);
                        }
                        // Un dossier qui est lui-même un pack (`free-assets/`) : pack officiel du projet.
                        p.official = true;
                        patches.push(p);
                    }
                    Err(e) => log::warn!("patch {} ignoré : {e}", dir.display()),
                }
            } else if dir.is_dir() {
                for p in PatchStack::load_dir(dir).patches {
                    patches.push(p);
                }
            }
        }
        patches
    }

    /// Applique les préférences du joueur sur les packs (`packs.toml`), avant toute lecture.
    pub fn with_pack_settings(self, settings: &archrust_patch::PackSettings) -> Self {
        if !settings.packs.is_empty() {
            let mut patches = self.patches.write().unwrap();
            patches.apply_settings(settings);
            log_packs(&patches);
        }
        self
    }

    /// Copie de la pile des packs (liste des Options, contrôle d'un pack).
    pub fn pack_stack(&self) -> PatchStack {
        self.patches.read().unwrap().clone()
    }

    /// Empreinte des dossiers de packs des joueurs (`patches/`, `assets/`) : elle change quand un pack
    /// y est déposé, modifié ou retiré. Le pack officiel (`free-assets/`, avec son `patch.toml`) n'est
    /// pas surveillé : son atelier compte des milliers de fichiers.
    pub fn pack_signature(&self) -> u64 {
        let watched: Vec<PathBuf> = self.patch_dirs.iter().filter(|d| !d.join("patch.toml").is_file()).cloned().collect();
        archrust_patch::signature(&watched)
    }

    /// Relit les dossiers de packs en cours de jeu, avec les préférences du joueur. Les textures et
    /// modèles déjà décodés sont oubliés ; rend les motifs de textures fournis avant ou après le
    /// rechargement, pour que l'appelant renvoie au GPU les textures concernées.
    pub fn reload_packs(&self, settings: &archrust_patch::PackSettings) -> Vec<String> {
        let mut fresh = Self::load_packs(&self.patch_dirs);
        fresh.apply_settings(settings);
        log_packs(&fresh);
        let texture_patterns = |s: &PatchStack| -> Vec<String> {
            s.patches.iter().filter(|p| p.enabled).flat_map(|p| p.manifest.textures.iter().map(|t| t.pattern.clone())).collect()
        };
        let mut touched = texture_patterns(&self.patches.read().unwrap());
        touched.extend(texture_patterns(&fresh));
        touched.sort();
        touched.dedup();
        *self.patches.write().unwrap() = fresh;
        self.textures.lock().unwrap().clear();
        self.models.lock().unwrap().clear();
        *self.sysstr.lock().unwrap() = None;
        touched
    }

    /// Shaders `name` fournis par les packs actifs (pack, source WGSL), du plus prioritaire au moins prioritaire.
    pub fn pack_shaders(&self, name: &str) -> Vec<(String, String)> {
        let packs = self.patches.read().unwrap();
        packs
            .candidates(archrust_patch::ResourceKind::Shader, name)
            .iter()
            .filter_map(|r| match packs.read_resolved(r) {
                Ok(bytes) => Some((r.patch_id.clone(), String::from_utf8_lossy(&bytes).into_owned())),
                Err(e) => {
                    log::warn!("shader « {name} » du pack {} illisible : {e}", r.patch_id);
                    None
                }
            })
            .collect()
    }

    /// Jeux d'effets du client (`effect/ini/new/efffile_set.eff` + `efffile_var.eff`), en cache.
    /// Sans client ou sans ces fichiers : table vide (un message de débogage).
    pub fn effect_sets(&self) -> Arc<archrust_data::EffectSets> {
        let mut slot = self.effect_sets.lock().unwrap();
        if let Some(s) = &*slot {
            return s.clone();
        }
        let loaded = (|| -> Result<archrust_data::EffectSets> {
            let set = self.read_file("effect/ini/new/efffile_set.eff")?;
            let var = self.read_file("effect/ini/new/efffile_var.eff")?;
            Ok(archrust_data::EffectSets::parse(&set, &var))
        })();
        let sets = match loaded {
            Ok(s) => {
                log::debug!("jeux d'effets : {} fiches", s.len());
                s
            }
            Err(e) => {
                log::debug!("jeux d'effets indisponibles ({e:#}) : table vide");
                archrust_data::EffectSets::default()
            }
        };
        let sets = Arc::new(sets);
        *slot = Some(sets.clone());
        sets
    }

    /// Raccourci : client + dossiers `free-assets/` et `patches/` du dépôt.
    pub fn with_defaults(game_dir: Option<PathBuf>) -> Self {
        Self::new(
            game_dir,
            &[PathBuf::from("free-assets"), PathBuf::from("patches")],
        )
    }

    pub fn has_client(&self) -> bool {
        self.game_dir.is_some()
    }

    fn game_dir(&self) -> Result<&Path> {
        self.game_dir
            .as_deref()
            .ok_or_else(|| anyhow!("aucun client ArchLord (mode sans client)"))
    }

    /// Pack du dossier `dir` (chemin du client, normalisé ici), ou `None` s'il n'y a pas de
    /// `Reference.Dat` dans ce dossier. Le résultat, présent ou absent, est mis en cache.
    fn pack_opt(&self, dir: &str) -> Result<Option<Arc<Pack>>> {
        let key = normalize_client_path(dir);
        if let Some(p) = self.packs.lock().unwrap().get(&key) {
            return Ok(p.clone());
        }
        let disk = if key == "root" {
            self.game_dir()?.to_path_buf()
        } else {
            self.game_dir()?.join(key.replace('\\', "/"))
        };
        let find = |name: &str| {
            std::fs::read_dir(&disk)
                .ok()?
                .flatten()
                .map(|e| e.path())
                .find(|p| {
                    p.file_name()
                        .map(|f| f.to_string_lossy().eq_ignore_ascii_case(name))
                        .unwrap_or(false)
                })
        };
        let pack = match (find("Reference.Dat"), find("Data.Dat")) {
            (Some(ref_path), Some(data_path)) => {
                let index = PackIndex::parse_encrypted(&std::fs::read(&ref_path)?)
                    .with_context(|| format!("index {}", ref_path.display()))?;
                let data = File::open(&data_path)?;
                log::debug!("pack {key} : {} entrées", index.entries.len());
                Some(Arc::new(Pack {
                    index,
                    data: Mutex::new(data),
                }))
            }
            _ => None,
        };
        self.packs.lock().unwrap().insert(key, pack.clone());
        Ok(pack)
    }

    fn pack(&self, rel_dir: &str) -> Result<Arc<Pack>> {
        self.pack_opt(rel_dir)?
            .ok_or_else(|| anyhow!("pack {rel_dir} : Reference.Dat absent"))
    }

    fn read_entry(pack: &Pack, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(entry) = pack.index.find(name).cloned() else {
            return Ok(None);
        };
        let mut f = pack.data.lock().unwrap();
        Ok(Some(pack.index.read_entry(&mut *f, &entry)?))
    }

    /// Ouvre un fichier par son chemin client (`character\a0000060.ecl`, `texture/world/x.tx1`…)
    /// en suivant le système de fichiers virtuel d'Archonia.exe :
    ///
    /// 1. si un pack existe pour le dossier, seule son entrée compte (aucun repli sur le disque) ;
    /// 2. sinon, le fichier en clair est lu sur le disque ;
    /// 3. si rien n'est trouvé et que `overlay` est vrai, l'entrée `dossier\fichier` du pack de
    ///    surcharge `etc` est lue et déchiffrée (AES-GCM, seconde clé).
    ///
    /// Un fichier demandé directement dans le dossier `etc` est lui aussi déchiffré, comme le fait
    /// le client. Les patchs d'ArchRust ne sont pas consultés ici. `Ok(None)` = introuvable.
    pub fn open(&self, path: &str, overlay: bool) -> Result<Option<Vec<u8>>> {
        let (dir, file) = split_client_path(path);
        let mut found = match self.pack_opt(&dir)? {
            Some(pack) => Self::read_entry(&pack, &file)?,
            None => {
                let rel = if dir == "root" {
                    file.clone()
                } else {
                    format!("{dir}\\{file}")
                };
                let disk = self.game_dir()?.join(rel.replace('\\', "/"));
                if disk.is_file() {
                    Some(std::fs::read(&disk)?)
                } else {
                    // Windows ignore la casse ; on fait de même sur les autres systèmes.
                    find_case_insensitive(self.game_dir()?, &rel)
                        .map(std::fs::read)
                        .transpose()?
                }
            }
        };
        if dir == OVERLAY_DIR {
            if let Some(raw) = found.take() {
                found = Some(
                    decrypt_overlay_entry(&raw).map_err(|e| anyhow!("{path} (pack etc) : {e}"))?,
                );
            }
        }
        if found.is_none() && overlay && dir != OVERLAY_DIR {
            if let Some(pack) = self.pack_opt(OVERLAY_DIR)? {
                if let Some(raw) = Self::read_entry(&pack, &format!("{dir}\\{file}"))? {
                    log::debug!("{dir}\\{file} servi par le pack de surcharge etc");
                    found = Some(
                        decrypt_overlay_entry(&raw)
                            .map_err(|e| anyhow!("{path} (pack etc) : {e}"))?,
                    );
                }
            }
        }
        Ok(found)
    }

    /// Lit une entrée d'un pack (`rel_dir` = dossier du pack, `name` = nom dans l'index), avec le
    /// repli du client sur le pack de surcharge `etc`.
    pub fn read_packed(&self, rel_dir: &str, name: &str) -> Result<Vec<u8>> {
        self.open(&format!("{rel_dir}\\{name}"), true)?
            .ok_or_else(|| anyhow!("{name} absent du pack {rel_dir}"))
    }

    /// Entrées (nom, taille) d'un pack du client ; `None` si le dossier n'a pas de pack.
    pub fn pack_listing(&self, rel_dir: &str) -> Option<Vec<(String, u64)>> {
        let pack = self.pack_opt(rel_dir).ok()??;
        Some(pack.index.entries.iter().map(|e| (e.name.clone(), e.size)).collect())
    }

    /// Noms des entrées d'un pack.
    pub fn list_packed(&self, rel_dir: &str) -> Result<Vec<String>> {
        Ok(self
            .pack(rel_dir)?
            .index
            .entries
            .iter()
            .map(|e| e.name.clone())
            .collect())
    }

    /// Fichier brut du client, en passant par les données du serveur (tables `ini*/` seulement), les
    /// patchs (`[[files]]`) puis le système de fichiers virtuel du client (packs, disque, surcharge `etc`).
    pub fn read_file(&self, rel_path: &str) -> Result<Vec<u8>> {
        if let Some(bytes) = self.from_server_data(rel_path) {
            return Ok(bytes);
        }
        if let Some((bytes, res)) = self.from_packs(ResourceKind::File, rel_path, |b, _| Ok(b)) {
            log::debug!("{rel_path} fourni par le pack {}", res.patch_id);
            return Ok(bytes);
        }
        self.open(rel_path, true)?
            .ok_or_else(|| anyhow!("{rel_path} introuvable dans le client"))
    }

    /// Ressource fournie par les packs actifs, du plus prioritaire au moins prioritaire : un fichier
    /// absent ou que `decode` refuse est signalé dans le journal, et le pack suivant est essayé.
    /// `None` : aucun pack ne la fournit utilisablement (l'appelant passe aux données d'origine).
    fn from_packs<T>(&self, kind: ResourceKind, key: &str, decode: impl Fn(Vec<u8>, &Resolved) -> Result<T>) -> Option<(T, Resolved)> {
        let patches = self.patches.read().unwrap();
        for r in patches.candidates(kind, key) {
            match patches.read_resolved(&r).map_err(anyhow::Error::from).and_then(|b| decode(b, &r)) {
                Ok(v) => return Some((v, r)),
                Err(e) => log::warn!("pack {} : {key} inutilisable ({e:#}), essai du suivant", r.patch_id),
            }
        }
        None
    }

    /// Table `ini` déchiffrée (cache). `dir` = `ini`, `ini_fr`… Sans client, une table absente est
    /// vide plutôt qu'une erreur.
    pub fn table(&self, dir: &str, file: &str) -> Result<Arc<IniTable>> {
        let key = format!("{dir}/{file}").to_ascii_lowercase();
        if let Some(t) = self.tables.lock().unwrap().get(&key) {
            return Ok(t.clone());
        }
        let raw = match self.read_file(&format!("{dir}/{file}")) {
            Ok(r) => r,
            Err(e) if !self.has_client() => {
                log::debug!("table {dir}/{file} absente sans client ({e}) : table vide");
                let empty = Arc::new(IniTable::default());
                self.tables.lock().unwrap().insert(key, empty.clone());
                return Ok(empty);
            }
            Err(e) => return Err(e),
        };
        // Les tables de langue (`ini_fr`…) et les données du serveur sont en clair.
        let mut table = IniTable::parse(&decode_table_text(&raw, dir));
        // Archonia charge `ItemTemplateAll.ini` puis `ItemTemplateAll2.ini` (chaînes en 0x140e2acf0 et
        // 0x140e2ad08, lues l'une après l'autre en 0x1400f7cab) : les objets récents (ailes TID 60731…)
        // ne sont que dans la seconde. Les deux n'ont pas les mêmes numéros de colonnes : fusion par
        // nom de colonne.
        // Une table écrite par le serveur (`server-data/`) ne reçoit que la seconde du serveur : les
        // objets d'Archonia ne reviennent pas par `ItemTemplateAll2.ini` du client.
        if file.eq_ignore_ascii_case("ItemTemplateAll.ini") {
            if self.from_server_data(&format!("{dir}/{file}")).is_some() {
                if let Some(second) = self.server_text(dir, "ItemTemplateAll2.ini") {
                    table.merge_positional(IniTable::parse(&second));
                }
            } else if let Ok(second) = self.table(dir, "ItemTemplateAll2.ini") {
                table.merge_positional((*second).clone());
            }
        }
        let table = Arc::new(table);
        self.tables.lock().unwrap().insert(key, table.clone());
        Ok(table)
    }

    /// Texte d'une table (`dir` = `ini`, `ini_fr`…) par [`Assets::read_file`] (données du serveur,
    /// packs, client), en clair ou déchiffré, dans la page de code du dossier.
    pub fn read_text(&self, dir: &str, file: &str) -> Result<String> {
        Ok(decode_table_text(&self.read_file(&format!("{dir}/{file}"))?, dir))
    }

    /// Texte d'une table pris dans les données du serveur seulement (`None` s'il n'y est pas).
    pub fn server_text(&self, dir: &str, file: &str) -> Option<String> {
        self.from_server_data(&format!("{dir}/{file}")).map(|raw| decode_table_text(&raw, dir))
    }

    /// Texture par nom RenderWare (ex. `A00005AA`), décodée en RGBA8. Une texture introuvable
    /// (patchs puis client) est remplacée par un substitut généré, pour que la scène reste lisible.
    pub fn texture(&self, name: &str) -> Result<Arc<RgbaImage>> {
        let key = name.to_ascii_lowercase();
        if let Some(t) = self.textures.lock().unwrap().get(&key) {
            return Ok(t.clone());
        }
        let img = match self.load_texture_uncached(&key) {
            Ok(i) => i,
            Err(e) => {
                log::debug!("texture {name} : {e} → substitut");
                placeholder_texture(&key)
            }
        };
        let img = Arc::new(img);
        self.textures.lock().unwrap().insert(key, img.clone());
        Ok(img)
    }

    /// Vrai si la texture existe (patchs, client) ; `texture` rend sinon un substitut (diagnostics).
    pub fn texture_found(&self, name: &str) -> bool {
        self.load_texture_uncached(&name.to_ascii_lowercase()).is_ok()
    }

    fn load_texture_uncached(&self, name: &str) -> Result<RgbaImage> {
        // 1. Packs de ressources, dans l'ordre ; une image illisible passe la main au suivant.
        if let Some((img, res)) = self.from_packs(ResourceKind::Texture, name, |bytes, _| Ok(image::load_from_memory(&bytes)?.to_rgba8())) {
            return Ok(RgbaImage {
                width: img.width(),
                height: img.height(),
                data: img.into_raw(),
                uv_scale: res.scale,
                from_patch: Some(res.patch_id),
            });
        }
        // 2. Chemin de recherche du client, dans son ordre, avec la qualité de COption.ini. Le repli
        //    sur le pack `etc` est appliqué à chaque dossier : il contient des textures sous
        //    `texture\character\high\…`, ce qui n'a de sens que si le lecteur d'images l'utilise.
        self.game_dir()?;
        // Les modèles récents d'Archonia nomment leurs textures avec l'extension de l'image source
        // (`Anduril_DIFF.png`, `Red_Dragon_Cannon_D.jpg`) alors que le pack range `anduril_diff.tx1` ;
        // d'autres gardent l'extension dans le nom du fichier (`raven_female_body.png.tx1`). Les deux
        // formes sont essayées.
        let stem = [".png", ".jpg", ".jpeg", ".bmp", ".tga", ".dds"].iter().find_map(|e| name.strip_suffix(e));
        let mut raw = None;
        'search: for file in std::iter::once(format!("{name}.tx1")).chain(stem.map(|s| format!("{s}.tx1"))) {
            for dir in texture_search_path(&self.quality) {
                if let Some(b) = self.open(&format!("{dir}\\{file}"), true)? {
                    raw = Some(b);
                    break 'search;
                }
            }
        }
        let Some(raw) = raw else {
            // Pas de `.tx1` : certaines textures du monde sont des images ordinaires du pack, comme
            // le masque de fondu du sol `a0001c0t.tif` (TIFF 256×256 à quatre échantillons) dans
            // `texture\world`.
            // Nom déjà muni de son extension (`d03d57ac.png`) : l'image telle quelle d'abord.
            let named: Vec<String> = stem.map(|_| name.to_string()).into_iter().chain(["tif", "png", "bmp", "dds"].iter().map(|ext| format!("{name}.{ext}"))).collect();
            for file in named {
                let ext = file.rsplit('.').next().unwrap_or("").to_string();
                let ext = ext.as_str();
                for dir in texture_search_path(&self.quality) {
                    if let Some(bytes) = self.open(&format!("{dir}\\{file}"), true)? {
                        // TIFF : lecteur propre, qui garde le 4ᵉ échantillon (alpha des masques).
                        let (width, height, data) = if ext == "tif" {
                            let t = archrust_data::tiff::decode(&bytes)
                                .with_context(|| format!("image {dir}\\{file}"))?;
                            (t.width, t.height, t.rgba)
                        } else {
                            let img = image::load_from_memory(&bytes)
                                .with_context(|| format!("image {dir}\\{file}"))?
                                .to_rgba8();
                            (img.width(), img.height(), img.into_raw())
                        };
                        return Ok(RgbaImage {
                            width,
                            height,
                            data,
                            uv_scale: 1.0,
                            from_patch: None,
                        });
                    }
                }
            }
            return Err(anyhow!("texture {name} introuvable"));
        };
        let plain = capi_crypt(KEY_TEXTURE, &raw);
        let dict =
            TextureDictionary::parse(&plain).with_context(|| format!("dictionnaire {name}"))?;
        let tex = dict
            .textures
            .first()
            .ok_or_else(|| anyhow!("dictionnaire {name} vide"))?;
        let data = tex.to_rgba8()?;
        let mip = &tex.mips[0];
        Ok(RgbaImage {
            width: mip.width,
            height: mip.height,
            data,
            uv_scale: 1.0,
            from_patch: None,
        })
    }

    /// Image PNG/BMP/DDS d'un pack ou du disque (interface, icônes, cartes). Un patch `[[files]]`
    /// déclaré pour `rel_dir/name` (ex. `texture/ui/ac_base.png`) l'emporte sur le pack.
    pub fn image(&self, rel_dir: &str, name: &str) -> Result<RgbaImage> {
        let rel_path = format!("{rel_dir}/{name}");
        if let Some((img, res)) = self.from_packs(ResourceKind::File, &rel_path, |bytes, _| Ok(image::load_from_memory(&bytes)?.to_rgba8())) {
            log::debug!("{rel_path} fournie par le pack {}", res.patch_id);
            return Ok(RgbaImage {
                width: img.width(),
                height: img.height(),
                data: img.into_raw(),
                uv_scale: 1.0,
                from_patch: Some(res.patch_id),
            });
        }
        let bytes = self.open(&rel_path, true)?.ok_or_else(|| anyhow!("{rel_path} introuvable dans le client"))?;
        let img = image::load_from_memory(&bytes)
            .with_context(|| format!("décodage de {rel_path}"))?
            .to_rgba8();
        Ok(RgbaImage {
            width: img.width(),
            height: img.height(),
            data: img.into_raw(),
            uv_scale: 1.0,
            from_patch: None,
        })
    }

    /// Modèle RenderWare d'un pack (`character`, `object`, `effect/clump`…).
    pub fn clump(&self, rel_dir: &str, name: &str) -> Result<Arc<Clump>> {
        let key = format!("{rel_dir}/{name}").to_ascii_lowercase();
        if let Some(c) = self.clumps.lock().unwrap().get(&key) {
            return Ok(c.clone());
        }
        let bytes = self.read_packed(rel_dir, name)?;
        let clump = Arc::new(Clump::parse(&bytes).with_context(|| format!("clump {key}"))?);
        self.clumps.lock().unwrap().insert(key, clump.clone());
        Ok(clump)
    }

    /// Animation `.ean` par chemin client, avec le même système de ressources que modèles et
    /// textures (patchs, packs, disque et repli `etc`).
    pub fn animation(&self, name: &str) -> Result<Arc<EanFile>> {
        let path = if name.contains('/') || name.contains('\\') {
            normalize_client_path(name)
        } else {
            format!("character/animation/{}", name.to_ascii_lowercase())
        };
        let key = path.to_ascii_lowercase();
        if let Some(animation) = self.animations.lock().unwrap().get(&key) {
            return Ok(animation.clone());
        }
        let bytes = self.read_file(&path)?;
        let animation =
            Arc::new(EanFile::parse(&bytes).with_context(|| format!("animation {path}"))?);
        self.animations
            .lock()
            .unwrap()
            .insert(key, animation.clone());
        Ok(animation)
    }

    /// Modèle glTF/GLB remplaçant la clé logique `character/a0000060.ecl`, `world/D272,272.dff`…
    ///
    /// 1. un `[[models]]` d'un patch actif ;
    /// 2. sinon, comme `AgcmCharacter::LoadClump` du client : `<dossier>\<nom>.glb` à côté du
    ///    `.ecl`, dans le système de fichiers virtuel (packs, disque, surcharge `etc`).
    ///
    /// `None` si rien ne remplace le modèle ; `Some(Err)` si le fichier est illisible ou invalide.
    /// Le résultat est mis en cache.
    pub fn patched_model(&self, key: &str) -> Option<Result<Arc<PatchedModel>>> {
        let resolved = self.patches.read().unwrap().resolve(ResourceKind::Model, key).cloned();
        if let Some(res) = resolved {
            let cache_key = format!("{}:{}", res.patch_id, res.file).to_ascii_lowercase();
            if let Some(m) = self.models.lock().unwrap().get(&cache_key) {
                return Some(Ok(m.clone()));
            }
            return Some(self.load_patched_model(&res).map(|m| {
                let m = Arc::new(m);
                self.models.lock().unwrap().insert(cache_key, m.clone());
                m
            }));
        }
        self.client_gltf(key)
    }

    /// `.glb` natif du client remplaçant un `.ecl`/`.dff` (même dossier, même nom de base).
    fn client_gltf(&self, key: &str) -> Option<Result<Arc<PatchedModel>>> {
        if !self.has_client() {
            return None;
        }
        let path = normalize_client_path(key);
        let (stem, ext) = path.rsplit_once('.')?;
        if ext == "glb" || ext == "gltf" {
            return None;
        }
        let glb = format!("{stem}.glb");
        let cache_key = format!("client:{glb}");
        if let Some(m) = self.models.lock().unwrap().get(&cache_key) {
            return Some(Ok(m.clone()));
        }
        let bytes = match self.open(&glb, true) {
            Ok(Some(b)) => b,
            Ok(None) => return None,
            Err(e) => return Some(Err(e)),
        };
        let dir = glb
            .rsplit_once('\\')
            .map(|(d, _)| d.to_string())
            .unwrap_or_default();
        let neighbour = |rel: &str| -> Result<Vec<u8>> {
            if rel.split(['/', '\\']).any(|c| c == "..") {
                return Err(anyhow!("{rel} sort du dossier du modèle"));
            }
            self.open(&format!("{dir}\\{rel}"), true)?
                .ok_or_else(|| anyhow!("{rel} introuvable à côté de {glb}"))
        };
        Some(
            GltfModel::parse(&bytes, &neighbour)
                .with_context(|| format!("glTF du client {glb}"))
                .map(|model| {
                    log::info!(
                        "modèle glTF du client {glb} : {} maillage(s)",
                        model.meshes.len()
                    );
                    let m = Arc::new(PatchedModel {
                        model,
                        patch_id: "client".into(),
                        file: glb.clone(),
                        scale: 1.0,
                    });
                    self.models.lock().unwrap().insert(cache_key, m.clone());
                    m
                }),
        )
    }

    fn load_patched_model(&self, res: &Resolved) -> Result<PatchedModel> {
        let patch = self.patches.read().unwrap().patches[res.patch_index].clone();
        let bytes = patch.read(&res.file).map_err(|e| anyhow!("{e}"))?;
        // Les tampons et images d'un `.gltf` JSON sont lus à côté de lui, dans le même patch.
        let dir = res
            .file
            .replace('\\', "/")
            .rsplit_once('/')
            .map(|(d, _)| d.to_string());
        let neighbour = |rel: &str| -> Result<Vec<u8>> {
            if rel.split(['/', '\\']).any(|c| c == "..") {
                return Err(anyhow!("{rel} sort du patch"));
            }
            let path = match &dir {
                Some(d) => format!("{d}/{rel}"),
                None => rel.to_string(),
            };
            patch.read(&path).map_err(|e| anyhow!("{e}"))
        };
        let model = GltfModel::parse(&bytes, &neighbour)
            .with_context(|| format!("glTF {} du patch {}", res.file, res.patch_id))?;
        log::info!(
            "modèle {} du patch {} : {} maillage(s), {} image(s), {} nœud(s), échelle {}",
            res.file,
            res.patch_id,
            model.meshes.len(),
            model.images.len(),
            model.instances.len(),
            res.scale
        );
        Ok(PatchedModel {
            model,
            patch_id: res.patch_id.clone(),
            file: res.file.clone(),
            scale: res.scale,
        })
    }

    /// Archive MagPack d'une tuile du monde (`a`/`b` + numéro + `x.ma1`/`.ma2`).
    pub fn magpack(&self, prefix: char, tile: u32, ext: &str) -> Result<MagPack> {
        let name = format!("world/{prefix}{tile:06}x.{ext}");
        let bytes = self.read_file(&name)?;
        Ok(MagPack::parse(&bytes).with_context(|| name)?)
    }
}

/// Vrai si un fichier de table semble en clair (moins d'un octet de contrôle sur 20 dans les 256
/// premiers) : tables de langue d'Archonia, données du serveur. Sinon il est chiffré (RC4 des `ini`).
pub fn looks_plain(raw: &[u8]) -> bool {
    raw.iter().take(256).filter(|&&b| b < 0x20 && b != b'\r' && b != b'\n' && b != b'\t').count() * 20 < raw.len().min(256)
}

/// Texte d'un fichier de table du dossier `dir` : en clair ou déchiffré, converti depuis la page de
/// code du dossier ([`CodePage::for_dir`] : CP949 pour `ini`, Windows-1252 pour `ini_fr`…).
pub fn decode_table_text(raw: &[u8], dir: &str) -> String {
    let cp = CodePage::for_dir(dir);
    if looks_plain(raw) {
        archrust_data::ini::decode_text(raw, cp)
    } else {
        archrust_data::ini::decrypt_ini_with(raw, cp)
    }
}

/// Cherche `rel` (séparateurs `\`) sous `root` sans tenir compte de la casse, composant par
/// composant, comme le système de fichiers de Windows sur lequel le client est conçu.
pub(crate) fn find_case_insensitive(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut cur = root.to_path_buf();
    for comp in rel.split('\\').filter(|c| !c.is_empty()) {
        let direct = cur.join(comp);
        if direct.exists() {
            cur = direct;
            continue;
        }
        cur = std::fs::read_dir(&cur)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .map(|f| f.to_string_lossy().eq_ignore_ascii_case(comp))
                    .unwrap_or(false)
            })?;
    }
    cur.is_file().then_some(cur)
}

/// Substitut de texture : damier 64 × 64 dont les deux couleurs dérivent du nom, pour distinguer
/// les ressources manquantes les unes des autres sans fichier.
pub fn placeholder_texture(name: &str) -> RgbaImage {
    let mut h: u32 = 0x811c_9dc5;
    for b in name.bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    let base = [
        96 + (h & 0x3f) as u8,
        96 + ((h >> 8) & 0x3f) as u8,
        96 + ((h >> 16) & 0x3f) as u8,
    ];
    let light = base.map(|c| c.saturating_add(70));
    let (w, hgt) = (64u32, 64u32);
    let mut data = Vec::with_capacity((w * hgt * 4) as usize);
    for y in 0..hgt {
        for x in 0..w {
            let c = if ((x / 8) + (y / 8)) % 2 == 0 {
                base
            } else {
                light
            };
            data.extend_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    RgbaImage {
        width: w,
        height: hgt,
        data,
        uv_scale: 1.0,
        from_patch: Some("substitut".into()),
    }
}

/// Numéro de tuile (`a001717x`) à partir de coordonnées de secteur (`C272,272`) : 16 secteurs par
/// tuile, les tuiles sont numérotées `yy` `xx` sur deux chiffres chacune.
pub fn tile_of_sector(sx: i32, sy: i32) -> u32 {
    let tx = (sx / 16) as u32;
    let ty = (sy / 16) as u32;
    tx * 100 + ty
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "nécessite ARCHRUST_GAME_DIR et les packs du client"]
    fn icones_buffs_reelles_sans_substitut() {
        let game = std::env::var_os("ARCHRUST_GAME_DIR").expect("ARCHRUST_GAME_DIR requis");
        let assets = Assets::new(Some(game.into()), &[]);
        for nom in ["q0000004", "q0000008", "q00000e5", "q0000148", "q00001c4"] {
            let raw = assets.read_packed("texture/skill", &format!("{nom}.tx1")).expect("icône du pack skill");
            let plain = capi_crypt(KEY_TEXTURE, &raw);
            let dict = TextureDictionary::parse(&plain).unwrap();
            let direct = dict.textures.first().expect("texture du dictionnaire");
            assert!(assets.texture_found(nom), "{nom} introuvable");
            let image = assets.texture(&nom.to_ascii_uppercase()).unwrap();
            assert_ne!(image.from_patch.as_deref(), Some("substitut"), "{nom}");
            assert_eq!((image.width, image.height), (direct.width, direct.height), "{nom}");
            assert_eq!(image.data, direct.to_rgba8().unwrap(), "pixels de {nom}");
            assert!(image.data.chunks_exact(4).any(|p| p[3] != 0), "{nom} transparent");
            println!("{nom} : {}x{}, pixels du pack skill identiques, sans substitut", image.width, image.height);
        }
    }

    #[test]
    fn no_client_mode_gives_placeholders() {
        let assets = Assets::new(None, &[]);
        assert!(!assets.has_client());
        let t = assets.texture("a0057aab").unwrap();
        assert_eq!((t.width, t.height), (64, 64));
        assert_eq!(t.from_patch.as_deref(), Some("substitut"));
        assert!(assets
            .table("ini", "charactertemplateclient.ini")
            .unwrap()
            .is_empty());
        assert!(assets.clump("character", "a0000060.ecl").is_err());
        assert!(assets.read_packed("character", "x").is_err());
    }

    #[test]
    fn client_paths_and_quality() {
        assert_eq!(
            split_client_path("Character\\A0000060.ecl"),
            ("character".into(), "a0000060.ecl".into())
        );
        assert_eq!(
            split_client_path("texture/world/high/x.tx1"),
            ("texture\\world\\high".into(), "x.tx1".into())
        );
        assert_eq!(
            split_client_path(".\\Base.dat"),
            ("root".into(), "base.dat".into())
        );
        let q = TextureQuality::from_coption(
            "[Patch_Option]\nTexCharacter=1\nTexObject=2\nTexEffect=3\nTexWorld=0\n",
        );
        assert_eq!(
            q,
            TextureQuality {
                character: Quality::High,
                object: Quality::Medium,
                effect: Quality::Low,
                world: Quality::Base
            }
        );
        let path = texture_search_path(&q);
        assert_eq!(path[0], "texture\\effect\\low");
        assert_eq!(path[1], "texture\\ui");
        assert_eq!(path[2], "texture\\character\\high");
        assert_eq!(path[3], "texture\\object\\medium");
        assert_eq!(path[4], "texture\\world");
        assert_eq!(path[9], "texture\\notpacked");
        assert_eq!(path[10], "texture\\amboccl");
        assert_eq!(path.len(), 12);
    }

    #[test]
    fn placeholder_colours_depend_on_name() {
        let a = placeholder_texture("a");
        let b = placeholder_texture("b");
        assert_ne!(a.data, b.data);
    }

    #[test]
    fn tile_numbering() {
        // a001717x contient C272,272 … C287,287 : 272/16 = 17.
        assert_eq!(tile_of_sector(272, 272), 1717);
        assert_eq!(tile_of_sector(287, 272), 1717);
        assert_eq!(tile_of_sector(288, 272), 1817);
    }

    /// Un `[[files]]` de patch l'emporte sur le pack pour une image d'interface, et le TIFF RGBA
    /// non compressé (cadres `et_*`/`tb_*` du client) est décodé.
    #[test]
    fn unreadable_pack_texture_falls_back_to_next_pack() {
        use image::ImageEncoder;
        let root = std::env::temp_dir().join(format!("archrust-packs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let pack = |dir: &std::path::Path, id: &str, priority: i32, bytes: &[u8]| {
            std::fs::create_dir_all(dir.join("tex")).unwrap();
            std::fs::write(dir.join("patch.toml"), format!("[patch]\nid = \"{id}\"\nname = \"{id}\"\npriority = {priority}\n\n[[textures]]\nmatch = \"a0057aab\"\nfile = \"tex/a.png\"\n")).unwrap();
            std::fs::write(dir.join("tex/a.png"), bytes).unwrap();
        };
        let mut png = std::io::Cursor::new(Vec::new());
        image::codecs::png::PngEncoder::new(&mut png).write_image(&[1, 2, 3, 255], 1, 1, image::ExtendedColorType::Rgba8).unwrap();
        let png = png.into_inner();
        pack(&root.join("patches/haut"), "haut", 100, b"pas une image");
        pack(&root.join("patches/bas"), "bas", 1, &png);
        pack(&root.join("officiel"), "officiel", 1000, &png);
        let assets = Assets::new(None, &[root.join("officiel"), root.join("patches")]);
        let stack = assets.pack_stack();
        let ids: Vec<_> = stack.patches.iter().map(|p| p.manifest.patch.id.as_str()).collect();
        assert_eq!(ids, ["haut", "bas", "officiel"], "le pack officiel passe après la communauté");
        let t = assets.texture("a0057aab").unwrap();
        assert_eq!((t.from_patch.as_deref(), t.data.as_slice()), (Some("bas"), &[1u8, 2, 3, 255][..]), "« haut » illisible : pack suivant");
        // Le joueur désactive « bas » : le pack officiel répond.
        let mut settings = archrust_patch::PackSettings::default();
        settings.packs.push(archrust_patch::PackChoice { id: "bas".into(), enabled: false, priority: None });
        let assets = Assets::new(None, &[root.join("officiel"), root.join("patches")]).with_pack_settings(&settings);
        assert_eq!(assets.texture("a0057aab").unwrap().from_patch.as_deref(), Some("officiel"));

        // Dossier `assets/` : une texture déposée en cours de jeu s'applique au rechargement.
        let dirs = [root.join("officiel"), root.join("patches"), root.join("assets")];
        std::fs::create_dir_all(root.join("assets/textures")).unwrap();
        std::fs::create_dir_all(root.join("assets/sounds")).unwrap();
        let assets = Assets::new(None, &dirs).with_pack_settings(&settings);
        assert_eq!(assets.texture("a0057aab").unwrap().from_patch.as_deref(), Some("officiel"));
        let before = assets.pack_signature();
        std::fs::write(root.join("assets/textures/A0057AAB.png"), &png).unwrap();
        assert_ne!(before, assets.pack_signature(), "dépôt détecté");
        let touched = assets.reload_packs(&settings);
        assert!(touched.iter().any(|t| t.eq_ignore_ascii_case("a0057aab")), "{touched:?}");
        assert_eq!(assets.texture("a0057aab").unwrap().from_patch.as_deref(), Some("assets-textures"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Couche des données du serveur : avant le pack officiel et le client pour les tables `ini*/`, en
    /// clair et en CP949, sans toucher aux autres ressources ; une table absente retombe sur les packs.
    #[test]
    fn server_data_layer_comes_first() {
        let root = std::env::temp_dir().join(format!("archrust-server-layer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (game, pack, server) = (root.join("Game"), root.join("officiel"), root.join("server-data"));
        for d in [game.join("ini"), pack.join("files"), server.join("ini"), server.join("ini_fr")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(game.join("ini/itemdatatable.txt"), "TID\tName\r\n1\tclient\r\n").unwrap();
        std::fs::write(game.join("ini/levelupexp.txt"), "level\texp\r\n1\t10\r\n").unwrap();
        std::fs::write(pack.join("patch.toml"), "[patch]\nid = \"officiel\"\nname = \"officiel\"\npriority = 1000\n\n[[files]]\npath = \"ini/itemdatatable.txt\"\nfile = \"files/item.txt\"\n\n[[files]]\npath = \"ini/levelupexp.txt\"\nfile = \"files/exp.txt\"\n").unwrap();
        std::fs::write(pack.join("files/item.txt"), "TID\tName\r\n1\tpack\r\n").unwrap();
        std::fs::write(pack.join("files/exp.txt"), "level\texp\r\n1\t20\r\n").unwrap();
        let mut item = b"TID\tName\tDescription\r\n1\tserveur\t".to_vec();
        item.extend(archrust_data::ini::encode_cp949("검"));
        item.extend(b"\r\n");
        std::fs::write(server.join("ini/ItemDataTable.txt"), &item).unwrap();
        std::fs::write(server.join("ini/RegionTemplate.ini"), "[12]\r\nName=Serveur\r\nLevelMin=46\r\n").unwrap();
        std::fs::write(server.join("ini_fr/itemdatatable.txt"), b"TID\tName\r\n1\t\xc9p\xe9e\r\n").unwrap();
        std::fs::write(server.join(crate::server_data::MANIFEST_FILE), "fingerprint = \"f00d\"\n").unwrap();

        let without = Assets::new(Some(game.clone()), &[pack.clone()]);
        assert!(without.server_data().is_none());
        assert_eq!(without.read_text("ini", "itemdatatable.txt").unwrap(), "TID\tName\r\n1\tpack\r\n", "sans couche : le pack");

        let assets = Assets::new(Some(game.clone()), &[pack.clone()]).with_server_data(Some(&server));
        assert_eq!(assets.server_data().and_then(|d| d.fingerprint()), Some("f00d"));
        assert_eq!(assets.read_text("ini", "itemdatatable.txt").unwrap(), "TID\tName\tDescription\r\n1\tserveur\t검\r\n", "serveur avant le pack, CP949");
        assert_eq!(assets.read_text("ini_fr", "ItemDataTable.txt").unwrap(), "TID\tName\r\n1\tÉpée\r\n", "dossier de langue en Windows-1252");
        assert_eq!(assets.read_text("ini", "levelupexp.txt").unwrap(), "level\texp\r\n1\t20\r\n", "absente du serveur : le pack");
        assert_eq!(assets.server_text("ini", "levelupexp.txt"), None);
        let region = assets.table("ini", "regiontemplate.ini").unwrap();
        assert_eq!(region.section("12").and_then(|s| s.get_i64("LevelMin")), Some(46), "table INI en clair");
        // Le joueur désactive le pack : le serveur répond toujours.
        let mut settings = archrust_patch::PackSettings::default();
        settings.packs.push(archrust_patch::PackChoice { id: "officiel".into(), enabled: false, priority: None });
        let assets = Assets::new(Some(game.clone()), &[pack.clone()]).with_pack_settings(&settings).with_server_data(Some(&server));
        assert!(assets.read_text("ini", "itemdatatable.txt").unwrap().contains("serveur"));
        assert_eq!(assets.read_text("ini", "levelupexp.txt").unwrap(), "level\texp\r\n1\t10\r\n", "pack désactivé : le client");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn patched_ui_image_tiff_wins_over_pack() {
        use image::ImageEncoder;
        let dir = std::env::temp_dir().join(format!("archrust-ui-patch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("files")).unwrap();
        std::fs::write(dir.join("patch.toml"), "[patch]\nid = \"t\"\nname = \"t\"\npriority = 5\n\n[[files]]\npath = \"texture/ui/tb_back.tif\"\nfile = \"files/tb_back.tif\"\n").unwrap();
        let rgba: Vec<u8> = (0..4u8).flat_map(|i| [10 * i, 20 * i, 30 * i, 100 + i]).collect();
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::codecs::tiff::TiffEncoder::new(&mut cursor).write_image(&rgba, 2, 2, image::ExtendedColorType::Rgba8).unwrap();
        std::fs::write(dir.join("files/tb_back.tif"), cursor.into_inner()).unwrap();

        let assets = Assets::new(None, &[dir.clone()]);
        let img = assets.image("texture/ui", "TB_BACK.TIF").unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(img.from_patch.as_deref(), Some("t"));
        assert_eq!(img.data, rgba);
        assert!(assets.image("texture/ui", "absent.png").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Dossier des textes du client pour la langue choisie, comme Archonia (`ini` pour l'anglais, sinon
/// `ini_de`, `ini_fr`, `ini_es`, `ini_zh`, `ini_ko`, `ini_ja`) ; sans choix, le français. Portugais : `ini_pt`,
/// que le client n'a pas et que le serveur écrit dans ses données (`server-data/ini_pt`, textes repris de
/// Webzen) ; un fichier absent se lit dans `ini`.
static TEXT_DIR: std::sync::RwLock<&'static str> = std::sync::RwLock::new("ini_fr");

/// Dossier de textes d'un code de langue (`ui::LANGUAGES`) ; `ini` pour l'anglais et les langues inconnues.
pub fn text_dir_for(code: Option<&str>) -> &'static str {
    match code.map(|c| c.to_ascii_lowercase()) {
        None => "ini_fr",
        Some(c) => match c.split('-').next().unwrap_or("") {
            "fr" => "ini_fr",
            "de" => "ini_de",
            "es" => "ini_es",
            "pt" => "ini_pt",
            "ko" => "ini_ko",
            "ja" => "ini_ja",
            "zh" => "ini_zh",
            _ => "ini",
        },
    }
}

/// Fixe la langue des textes du client (au démarrage : les fenêtres et tables lues ensuite la suivent).
pub fn set_text_language(code: Option<&str>) {
    if let Ok(mut d) = TEXT_DIR.write() {
        *d = text_dir_for(code);
    }
}

/// Dossier de textes de la langue choisie.
pub fn text_dir() -> &'static str {
    TEXT_DIR.read().map(|d| *d).unwrap_or("ini_fr")
}

/// Langue des textes du client au format de WoW (`GetLocale()` des AddOns).
pub fn wow_locale() -> &'static str {
    match text_dir() {
        "ini" => "enUS",
        "ini_de" => "deDE",
        "ini_es" => "esES",
        "ini_pt" => "ptBR",
        "ini_ko" => "koKR",
        "ini_ja" => "jaJP",
        "ini_zh" => "zhCN",
        _ => "frFR",
    }
}

/// Dossiers où chercher un texte : celui de la langue, puis `ini` (anglais d'Archonia).
pub fn text_dirs() -> Vec<&'static str> {
    let d = text_dir();
    if d == "ini" { vec!["ini"] } else { vec![d, "ini"] }
}

#[cfg(test)]
mod langue_tests {
    use super::*;

    #[test]
    fn dossier_de_textes_par_langue() {
        assert_eq!(text_dir_for(Some("en")), "ini");
        assert_eq!(text_dir_for(Some("fr")), "ini_fr");
        assert_eq!(text_dir_for(Some("zh-CN")), "ini_zh");
        assert_eq!(text_dir_for(Some("pt-BR")), "ini_pt", "dossier écrit par le serveur");
        assert_eq!(text_dir_for(Some("it")), "ini");
        assert_eq!(text_dir_for(None), "ini_fr");
        assert_eq!(CodePage::for_dir("ini_ja"), CodePage::ShiftJis);
    }
}
