//! Which controls always ask the person, whatever app they are in: a
//! title that sends, pays, deletes, uploads or signs in. The same words as
//! Baaz's browser gate (a test in Baaz keeps the two lists equal), matched
//! the same way: whole words, lower case, in seven languages.

/// The word on the card for each kind, and the titles that make one.
pub const WORDS: &[(&str, &[&str])] = &[
    ("Upload", &["upload", "subir", "téléverser", "hochladen", "carregar", "carica", "अपलोड"]),
    ("Pay", &["pay", "buy", "purchase", "checkout", "order", "subscribe", "pagar", "comprar", "pedir", "suscribirse", "payer", "acheter", "commander", "zahlen", "bezahlen", "kaufen", "bestellen", "paga", "acquista", "ordina", "भुगतान", "खरीदें"]),
    ("Sign in", &["login", "signin", "acceder", "connexion", "anmelden", "entrar", "accedi", "लॉगिन"]),
    ("Delete", &["delete", "remove", "erase", "destroy", "eliminar", "borrar", "supprimer", "effacer", "löschen", "entfernen", "excluir", "apagar", "remover", "elimina", "cancella", "rimuovi", "हटाएं", "मिटाएं"]),
    ("Send", &["send", "submit", "post", "publish", "reply", "enviar", "publicar", "responder", "envoyer", "publier", "répondre", "senden", "absenden", "veröffentlichen", "antworten", "invia", "inviare", "pubblica", "rispondi", "भेजें", "प्रकाशित"]),
];

/// Sign-in phrases of more than one word.
pub const SIGN_IN_PHRASES: &[&str] = &["sign in", "log in", "iniciar sesión", "se connecter", "einloggen", "fazer login", "साइन इन"];

/// Desktop titles that always ask besides the shared ones: what a dialog
/// does to a file, a list or an account. The browser gate keeps its own list.
pub const DESKTOP_WORDS: &[(&str, &[&str])] = &[
    ("Delete", &["discard", "replace", "unsubscribe", "verwerfen", "descartar", "ignorer", "ersetzen", "reemplazar", "remplacer", "substituir", "sostituisci", "abbestellen"]),
    ("Confirm", &["confirm", "confirmar", "confirmer", "bestätigen", "conferma"]),
];

/// Desktop phrases of more than one word that always ask.
pub const DESKTOP_PHRASES: &[(&str, &str)] = &[
    ("Delete", "empty trash"),
    ("Delete", "empty bin"),
    ("Delete", "don't save"),
    ("Delete", "don\u{2019}t save"),
    ("Delete", "dont save"),
    ("Delete", "nicht sichern"),
    ("Delete", "ne pas enregistrer"),
    ("Delete", "no guardar"),
];

/// The card's word for a control titled `title`, or `None` when the agent
/// may press it without asking.
pub fn classify(title: &str) -> Option<&'static str> {
    if let Some(word) = classify_shared(title) {
        return Some(word);
    }
    let lower = title.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).collect();
    for (word, list) in DESKTOP_WORDS {
        if words.iter().any(|w| list.contains(w)) {
            return Some(word);
        }
    }
    DESKTOP_PHRASES.iter().find(|(_, phrase)| lower.contains(phrase)).map(|(word, _)| *word)
}

/// [`classify`] on the words shared with the browser gate.
fn classify_shared(title: &str) -> Option<&'static str> {
    let title = title.to_lowercase();
    let has = |words: &[&str]| {
        title
            .split(|c: char| !c.is_alphanumeric() && !matches!(c, '\u{0900}'..='\u{097F}'))
            .filter(|word| !word.is_empty())
            .any(|word| words.contains(&word))
    };
    for (word, words) in WORDS {
        if has(words) || (*word == "Sign in" && SIGN_IN_PHRASES.iter().any(|phrase| title.contains(phrase))) {
            return Some(word);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_that_send_pay_delete_upload_or_sign_in_ask() {
        for (title, word) in [
            ("Delete all", Some("Delete")),
            ("Move to Trash", None),
            ("Send", Some("Send")),
            ("Buy Now", Some("Pay")),
            ("Sign In…", Some("Sign in")),
            ("Upload file", Some("Upload")),
            ("Löschen", Some("Delete")),
            ("Increment", None),
            ("Deleted items", None),
            ("Empty Trash", Some("Delete")),
            ("Discard Changes", Some("Delete")),
            ("Don\u{2019}t Save", Some("Delete")),
            ("Don't Save", Some("Delete")),
            ("Replace", Some("Delete")),
            ("Erase", Some("Delete")),
            ("Remove from List", Some("Delete")),
            ("Unsubscribe", Some("Delete")),
            ("Pay", Some("Pay")),
            ("Purchase", Some("Pay")),
            ("Confirm", Some("Confirm")),
            ("Save", None),
            ("Replacement colours", None),
        ] {
            assert_eq!(classify(title), word, "{title}");
        }
    }
}
