/// Premier caractère invisible interdit : `(offset en octets, caractère)`.
/// U+FEFF n'est toléré qu'en tête de texte (BOM).
pub fn find_invisible(text: &str) -> Option<(usize, char)> {
    text.char_indices().find(|&(i, c)| match c {
        '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{2069}'
        | '\u{E0000}'..='\u{E007F}' => true,
        '\u{FEFF}' => i != 0,
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_zero_width_space() {
        let t = "ab\u{200B}cd";
        assert_eq!(find_invisible(t), Some((2, '\u{200B}')));
    }

    #[test]
    fn bom_at_start_is_allowed() {
        assert_eq!(find_invisible("\u{FEFF}hello"), None);
        assert_eq!(find_invisible("a\u{FEFF}"), Some((1, '\u{FEFF}')));
    }

    #[test]
    fn finds_bidi_and_tags() {
        assert!(find_invisible("x\u{202E}y").is_some());
        assert!(find_invisible("x\u{E0041}").is_some());
        assert!(find_invisible("x\u{2066}").is_some());
        assert!(find_invisible("x\u{2060}").is_some());
        assert_eq!(find_invisible("plain été 日本"), None);
    }
}
