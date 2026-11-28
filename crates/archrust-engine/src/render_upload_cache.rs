//! Derniers octets réellement envoyés dans un tampon d'instance, indépendants du maillage.
//! Un aperçu hors écran et la scène doivent partager ce cache comme leur tampon GPU.

/// Taille de l'uniforme d'instance (`InstanceUniform` de `render.rs`, vérifiée à la compilation) : 192 octets
/// depuis l'ambiante ajoutée (`DrawItem::ambient`, 2026-11-27).
pub const SIZE: usize = 192;

#[derive(Default)]
pub struct UploadCache {
    bytes: Option<[u8; SIZE]>,
}

impl UploadCache {
    /// Comparaison exacte : inclut matrice, teinte et paramètres temporels des lueurs.
    pub fn changed(&mut self, bytes: &[u8]) -> bool {
        let bytes: &[u8; SIZE] = bytes.try_into().expect("taille de l'uniforme d'instance");
        if self.bytes.as_ref() == Some(bytes) {
            return false;
        }
        self.bytes = Some(*bytes);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premiere_ecriture_et_tous_les_champs() {
        let mut cache = UploadCache::default();
        let mut bytes = [0; SIZE];
        assert!(cache.changed(&bytes));
        assert!(!cache.changed(&bytes));
        for i in 0..bytes.len() {
            bytes[i] ^= 1;
            assert!(cache.changed(&bytes), "octet {i}");
            assert!(!cache.changed(&bytes));
        }
    }

    #[test]
    fn apercu_reordonnancement_et_retour_scene() {
        let mut cache = UploadCache::default();
        let scene = [1; SIZE];
        let apercu = [2; SIZE];
        assert!(cache.changed(&scene));
        assert!(cache.changed(&apercu));
        assert!(cache.changed(&scene));
        assert!(!cache.changed(&scene));
    }
}
