//! Shaders du moteur remplaçables par un pack de ressources (`[[shaders]]` de `patch.toml`).
//!
//! [`load`] lit les remplacements avant la création du rendu ; [`source`] rend ensuite, pour un nom de [`NAMES`],
//! le shader du pack ou celui du moteur. Un remplacement est d'abord contrôlé : WGSL valide, mêmes points
//! d'entrée, mêmes attributs de sommets, aucune ressource inconnue du moteur ni bloc d'une autre taille. Un shader
//! refusé est signalé au journal et le suivant dans l'ordre des packs est essayé, puis celui du moteur : sans ce
//! contrôle, wgpu arrêterait le client à la création du pipeline.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::RwLock;
use wgpu::naga::{self, Binding, Module, ShaderStage, TypeInner};

/// Shaders du moteur : nom donné dans `[[shaders]]`, source d'origine.
pub const NAMES: [(&str, &str); 7] = [
    ("shader", include_str!("shader.wgsl")),
    ("terrain", include_str!("terrain.wgsl")),
    ("water", include_str!("water.wgsl")),
    ("grass", include_str!("grass.wgsl")),
    ("nature", include_str!("nature.wgsl")),
    ("sky", include_str!("sky.wgsl")),
    ("post", include_str!("post.wgsl")),
];

static REPLACED: RwLock<Option<HashMap<&'static str, String>>> = RwLock::new(None);

/// Lit les remplacements : `candidates` rend, pour un nom, les shaders des packs (pack, source), du plus
/// prioritaire au moins prioritaire. À appeler avant la création du rendu.
pub fn load(candidates: impl Fn(&str) -> Vec<(String, String)>) {
    let mut found = HashMap::new();
    for (name, original) in NAMES {
        for (pack, src) in candidates(name) {
            match check(original, &src) {
                Ok(()) => {
                    log::info!("shader « {name} » : celui du pack {pack}");
                    found.insert(name, src);
                    break;
                }
                Err(e) => log::warn!("shader « {name} » du pack {pack} refusé : {e}"),
            }
        }
    }
    *REPLACED.write().unwrap() = Some(found);
}

/// Source WGSL du shader `name` de [`NAMES`].
pub fn source(name: &str) -> Cow<'static, str> {
    if let Some(s) = REPLACED.read().unwrap().as_ref().and_then(|r| r.get(name)) {
        return Cow::Owned(s.clone());
    }
    Cow::Borrowed(NAMES.iter().find(|(n, _)| *n == name).map(|(_, s)| *s).expect("shader du moteur"))
}

fn parse(src: &str) -> Result<Module, String> {
    let module = naga::front::wgsl::parse_str(src).map_err(|e| e.emit_to_string(src))?;
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::default())
        .validate(&module)
        .map_err(|e| e.emit_to_string(src))?;
    Ok(module)
}

/// Type comparable d'un module à l'autre (les structures par leur taille).
fn type_key(m: &Module, ty: naga::Handle<naga::Type>) -> String {
    match &m.types[ty].inner {
        TypeInner::Struct { span, .. } => format!("bloc de {span} octets"),
        other => format!("{other:?}"),
    }
}

/// Ressources déclarées : (groupe, emplacement) → genre.
fn resources(m: &Module) -> HashMap<(u32, u32), String> {
    m.global_variables
        .iter()
        .filter_map(|(_, v)| {
            let b = v.binding.as_ref()?;
            Some(((b.group, b.binding), format!("{:?} {}", v.space, type_key(m, v.ty))))
        })
        .collect()
}

/// Emplacements `@location` d'une valeur d'entrée ou de sortie (structure dépliée), avec leur type et leur
/// interpolation.
fn locations(m: &Module, ty: naga::Handle<naga::Type>, binding: Option<&Binding>, out: &mut HashMap<u32, String>) {
    match (binding, &m.types[ty].inner) {
        (Some(Binding::Location { location, interpolation, sampling, .. }), _) => {
            out.insert(*location, format!("{} {interpolation:?} {sampling:?}", type_key(m, ty)));
        }
        (None, TypeInner::Struct { members, .. }) => {
            for f in members {
                locations(m, f.ty, f.binding.as_ref(), out);
            }
        }
        _ => {}
    }
}

type Interface = (HashMap<u32, String>, HashMap<u32, String>);

fn interface(m: &Module, e: &naga::EntryPoint) -> Interface {
    let (mut inputs, mut outputs) = (HashMap::new(), HashMap::new());
    for a in &e.function.arguments {
        locations(m, a.ty, a.binding.as_ref(), &mut inputs);
    }
    if let Some(r) = &e.function.result {
        locations(m, r.ty, r.binding.as_ref(), &mut outputs);
    }
    (inputs, outputs)
}

/// Toutes les entrées de `part` sont dans `whole`, à l'identique.
fn within<K: std::hash::Hash + Eq, V: PartialEq>(part: &HashMap<K, V>, whole: &HashMap<K, V>) -> bool {
    part.iter().all(|(k, v)| whole.get(k) == Some(v))
}

/// `src` peut-il remplacer `original` dans les pipelines du moteur ?
fn check(original: &str, src: &str) -> Result<(), String> {
    let (old, new) = (parse(original)?, parse(src)?);
    let known = resources(&old);
    for (at, kind) in resources(&new) {
        match known.get(&at) {
            None => return Err(format!("ressource @group({}) @binding({}) inconnue du moteur", at.0, at.1)),
            Some(k) if *k != kind => return Err(format!("ressource @group({}) @binding({}) : {kind} au lieu de {k}", at.0, at.1)),
            _ => {}
        }
    }
    for e in &old.entry_points {
        let Some(n) = new.entry_points.iter().find(|n| n.name == e.name && n.stage == e.stage) else {
            return Err(format!("point d'entrée « {} » absent", e.name));
        };
        let ((old_in, old_out), (new_in, new_out)) = (interface(&old, e), interface(&new, n));
        // Entrées : au plus celles d'origine. Sorties : toutes celles d'origine, que lit l'étape suivante ; un
        // fragment ne peut pas en ajouter (une seule image de rendu).
        if !within(&new_in, &old_in) {
            return Err(format!("« {} » : entrées différentes de celles du moteur", e.name));
        }
        if !within(&old_out, &new_out) || (e.stage == ShaderStage::Fragment && new_out.len() != old_out.len()) {
            return Err(format!("« {} » : sorties différentes de celles du moteur", e.name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shaders_du_moteur_acceptes() {
        for (name, src) in NAMES {
            check(src, src).unwrap_or_else(|e| panic!("{name} : {e}"));
        }
    }

    #[test]
    fn remplacement_controle() {
        let grass = NAMES[3].1;
        // Même interface, autre calcul : accepté.
        check(grass, &format!("{grass}\nfn ajout(x: f32) -> f32 {{ return x * 2.0; }}\n")).unwrap();
        assert!(check(grass, "ceci n'est pas du WGSL").is_err());
        assert!(check(grass, NAMES[5].1).is_err(), "shader d'un autre rendu");
        let extra = format!("{grass}\n@group(3) @binding(7) var t_extra: texture_2d<f32>;\n");
        assert!(check(grass, &extra).unwrap_err().contains("@group(3) @binding(7)"));
        let renamed = grass.replace("fn fs_", "fn autre_");
        assert_ne!(renamed, grass);
        assert!(check(grass, &renamed).unwrap_err().contains("absent"));
    }

    /// Un shader refusé laisse la place au suivant, puis à celui du moteur.
    #[test]
    fn repli() {
        let water = NAMES[2].1;
        let good = format!("{water}\n// pack\n");
        load(|n| match n {
            "water" => vec![("cassé".into(), "erreur".into()), ("bon".into(), good.clone())],
            "sky" => vec![("cassé".into(), "erreur".into())],
            _ => Vec::new(),
        });
        assert_eq!(source("water"), good);
        assert_eq!(source("sky"), NAMES[5].1);
        load(|_| Vec::new());
        assert_eq!(source("water"), water);
    }
}
