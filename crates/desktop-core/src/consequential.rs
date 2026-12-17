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

/// The card's word for a control titled `title`, or `None` when the agent
/// may press it without asking.
pub fn classify(title: &str) -> Option<&'static str> {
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
        ] {
            assert_eq!(classify(title), word, "{title}");
        }
    }
}
