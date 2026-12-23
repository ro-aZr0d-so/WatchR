//! Keyword search of the settings menu.

/// Words that find each settings section (lower case, accents removed).
const KEYWORDS: &[(&str, &str)] = &[
    ("interface", "interface langue zoom taille spotlight accueil carrousel catalogue affichage couleur accent theme oled"),
    ("player", "lecteur qualite 4k 1080p audio sous-titres sous titres langue taille episode suivant addons ordre telechargements hors-ligne supprimer vus"),
    ("device", "lecture application decodage materiel hdr diagnostic stockage cache sauvegarde restauration libmpv notifications discord bureau mpris logs journal"),
    ("server", "compte profil serveur connexion deconnexion synchronisation sync invitation code ami amis invisible gerer"),
    ("trakt", "trakt historique scrobble"),
    ("shortcuts", "raccourcis clavier touches espace plein ecran intro"),
    ("about", "aide propos version mise a jour"),
];

fn fold(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'â' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            _ => c,
        })
        .collect()
}

/// Every word of `query` starts a keyword of `section`; an empty query matches.
pub(super) fn matches(section: &str, query: &str) -> bool {
    let Some((_, words)) = KEYWORDS.iter().find(|(s, _)| *s == section) else {
        return false;
    };
    let query = fold(query);
    query
        .split_whitespace()
        .all(|q| words.split(' ').any(|w| w.starts_with(q)))
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn finds_sections_by_keyword_prefix_without_accents() {
        assert!(matches("interface", ""));
        assert!(matches("interface", "Zoo"));
        assert!(matches("player", "sous-titres"));
        assert!(matches("device", "décodage"));
        assert!(matches("server", "code ami"));
        assert!(!matches("trakt", "zoom"));
        assert!(!matches("unknown", ""));
    }
}
