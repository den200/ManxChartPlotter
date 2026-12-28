//! Text out of an XML file, whole.
//!
//! The reader hands `Fornæs &amp; Anholt` over in three pieces. Whoever takes
//! only the first, or only the last, loses a part of a name without a word.

use quick_xml::escape::resolve_xml_entity;
use quick_xml::events::{BytesRef, Event};
use quick_xml::{Error, Reader};

/// What `&amp;`, `&#230;` and the like stand for.
pub fn entity(r: &BytesRef<'_>) -> Result<String, Error> {
    if let Some(c) = r.resolve_char_ref()? {
        return Ok(c.to_string());
    }
    let name = r.decode()?;
    match resolve_xml_entity(&name) {
        Some(text) => Ok(text.to_string()),
        None => Err(quick_xml::escape::EscapeError::UnrecognizedEntity(0..name.len(), name.into_owned()).into()),
    }
}

fn piece(event: &Event<'_>) -> Option<Result<String, Error>> {
    match event {
        Event::Text(t) => Some(t.decode().map(|t| t.into_owned()).map_err(Error::from)),
        Event::GeneralRef(r) => Some(entity(r)),
        _ => None,
    }
}

/// The text that begins with `first`, read to its end and trimmed. The next
/// event is the tag behind it. Empty for the white space between two tags.
pub fn whole_text(reader: &mut Reader<&[u8]>, first: &Event<'_>) -> Result<String, Error> {
    let mut out = piece(first).unwrap_or_else(|| Ok(String::new()));
    loop {
        let mut ahead = reader.clone();
        let Ok(event) = ahead.read_event() else { break };
        let Some(next) = piece(&event) else { break };
        // Read on also when a piece is no good: the rest belongs to it.
        out = out.and_then(|o| next.map(|n| o + &n));
        *reader = ahead;
    }
    out.map(|o| o.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_in(xml: &str) -> (Result<String, Error>, bool) {
        let mut r = Reader::from_str(xml);
        assert!(matches!(r.read_event(), Ok(Event::Start(_))));
        let first = r.read_event().unwrap();
        let text = whole_text(&mut r, &first);
        (text, matches!(r.read_event(), Ok(Event::End(_))))
    }

    #[test]
    fn text_with_entities_comes_whole() {
        // XML 1.0, 4.1 and 4.6: character references and the five entities.
        for (xml, want) in [
            ("<a> Forn&#230;s &amp; Anholt </a>", "Fornæs & Anholt"),
            ("<a>&lt;1 m&gt; &quot;x&quot; &apos;y&#x27;</a>", "<1 m> \"x\" 'y'"),
            ("<a>plain</a>", "plain"),
            ("<a>\n  \n</a>", ""),
        ] {
            let (text, at_the_end) = text_in(xml);
            assert_eq!(text.unwrap(), want);
            assert!(at_the_end, "{xml}");
        }
    }

    #[test]
    fn an_unknown_entity_is_an_error_and_not_a_shorter_text() {
        let (text, at_the_end) = text_in("<a>one &nope; two</a>");
        assert!(text.is_err() && at_the_end);
    }
}
