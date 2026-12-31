//! What an X11 input method (ibus, fcitx) typed, as text. It comes as X's
//! compound text: ISO 2022, where escapes say which character set the bytes
//! after them are in. Which sets are used depends on the letters and on the
//! input method's locale: `п` is ISO 8859-5, or JIS X 0208 in Japanese, or Big5
//! in Taiwan.
//!
//! GPUI's own reader (crates.io's `xim-ctext` 0.3.0) knows UTF-8 and Japanese
//! only, and its caller panics on anything else, which closes the app. This one
//! takes its place and never fails: what it can't read becomes `U+FFFD`.
//!
//! The format: <https://www.x.org/releases/current/doc/xorg-docs/ctext/ctext.html>

use std::convert::Infallible;

use encoding_rs::{
    BIG5, EUC_JP, EUC_KR, Encoding, GBK, ISO_8859_2, ISO_8859_3, ISO_8859_4, ISO_8859_5, ISO_8859_6, ISO_8859_7, ISO_8859_8,
    ISO_8859_10, ISO_8859_13, ISO_8859_14, ISO_8859_15, ISO_8859_16, WINDOWS_874, WINDOWS_1252, WINDOWS_1254,
};

const ESC: u8 = 0x1b;
const CSI: u8 = 0x9b;
const UTF8_START: &[u8] = b"\x1b%G";
const UTF8_END: &[u8] = b"\x1b%@";

/// A character set, as designated for the bytes under 0x80 or for those from 0xa0.
#[derive(Clone, Copy)]
enum Charset {
    Ascii,
    /// JIS X 0201's left half: ASCII but for `¥` and `‾`.
    JisRoman,
    /// JIS X 0201's right half: half-width katakana.
    Katakana,
    /// JIS X 0212, which EUC-JP has behind a prefix.
    JisX0212,
    /// Any other, by an encoding that has it at 0xa0-0xff.
    High(&'static Encoding),
    Unknown,
}

/// Text as compound text, all of it in UTF-8.
pub fn utf8_to_compound_text(text: &str) -> Vec<u8> {
    [UTF8_START, text.as_bytes(), UTF8_END].concat()
}

/// Compound text as text. Never an error; the `Result` is what `zed-xim` expects.
pub fn compound_text_to_utf8(bytes: &[u8]) -> Result<String, Infallible> {
    // Without an escape it's Latin-1. Some input methods send bare UTF-8 all the
    // same, which Latin-1 text all but never looks like.
    if !bytes.contains(&ESC)
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        return Ok(text.into());
    }

    let mut out = String::with_capacity(bytes.len());
    let (mut low, mut high) = (Charset::Ascii, Charset::High(WINDOWS_1252));
    let mut rest = bytes;
    while let Some(&first) = rest.first() {
        rest = match first {
            ESC if rest.starts_with(UTF8_START) => {
                let text = &rest[UTF8_START.len()..];
                let end = text.windows(UTF8_END.len()).position(|w| w == UTF8_END);
                out.push_str(&String::from_utf8_lossy(&text[..end.unwrap_or(text.len())]));
                end.map_or(&[], |end| &text[end + UTF8_END.len()..])
            }
            ESC if rest.starts_with(b"\x1b%/") => extended_segment(&rest[3..], &mut out),
            ESC => {
                // Intermediate bytes, then a final one.
                let body = &rest[1..];
                let len = body.iter().take_while(|b| (0x20..0x30).contains(*b)).count();
                let (kind, after) = body.split_at(len);
                if let Some(&set) = after.first() {
                    match kind {
                        b"(" | b"$(" | b"$" => low = charset(kind, set),
                        b")" | b"-" | b"$)" => high = charset(kind, set),
                        _ => {}
                    }
                }
                after.get(1..).unwrap_or_default()
            }
            // The text's direction: up to a `]`.
            CSI => rest.iter().position(|b| *b == b']').map_or(&[], |end| &rest[end + 1..]),
            0x21..0x7f => run(rest, low, |b| (0x21..0x7f).contains(&b), &mut out),
            0xa0.. => run(rest, high, |b| b >= 0xa0, &mut out),
            _ => {
                // A space, a newline, a tab; none of the other controls from 0x80.
                if first < 0x80 {
                    out.push(first.into());
                }
                &rest[1..]
            }
        };
    }
    Ok(out)
}

/// The set an escape's final byte names. `kind` is what came before it.
fn charset(kind: &[u8], set: u8) -> Charset {
    use Charset::*;
    match (kind, set) {
        (b"(", b'B') => Ascii,
        (b"(", b'J') => JisRoman,
        (b")", b'I') => Katakana,
        (b"-", b'A') => High(WINDOWS_1252), // ISO 8859-1, the same from 0xa0
        (b"-", b'B') => High(ISO_8859_2),
        (b"-", b'C') => High(ISO_8859_3),
        (b"-", b'D') => High(ISO_8859_4),
        (b"-", b'F') => High(ISO_8859_7),
        (b"-", b'G') => High(ISO_8859_6),
        (b"-", b'H') => High(ISO_8859_8),
        (b"-", b'L') => High(ISO_8859_5),
        (b"-", b'M') => High(WINDOWS_1254), // ISO 8859-9, the same from 0xa0
        (b"-", b'T') => High(WINDOWS_874),  // TIS 620, Thai
        (b"-", b'V') => High(ISO_8859_10),
        (b"-", b'Y') => High(ISO_8859_13),
        (b"-", b'_') => High(ISO_8859_14),
        (b"-", b'b') => High(ISO_8859_15),
        (b"-", b'f') => High(ISO_8859_16),
        (b"$(" | b"$)" | b"$", b'A') => High(GBK), // GB 2312
        (b"$(" | b"$)" | b"$", b'B') => High(EUC_JP), // JIS X 0208
        (b"$(" | b"$)", b'C') => High(EUC_KR), // KS C 5601
        (b"$(" | b"$)", b'D') => JisX0212,
        _ => Unknown,
    }
}

/// Reads the bytes up to the first that isn't `part` of the run, and returns what's after them.
fn run<'a>(bytes: &'a [u8], set: Charset, part: impl Fn(u8) -> bool, out: &mut String) -> &'a [u8] {
    let (run, rest) = bytes.split_at(bytes.iter().take_while(|b| part(**b)).count());
    match set {
        Charset::Ascii => out.extend(run.iter().map(|b| char::from(b & 0x7f))),
        Charset::JisRoman => out.extend(run.iter().map(|b| match b & 0x7f {
            b'\\' => '¥',
            b'~' => '‾',
            b => b.into(),
        })),
        Charset::Katakana => out.extend(run.iter().map(|b| match b | 0x80 {
            b @ 0xa1..=0xdf => char::from_u32(0xff61 + u32::from(b - 0xa1)).unwrap_or(char::REPLACEMENT_CHARACTER),
            _ => char::REPLACEMENT_CHARACTER,
        })),
        Charset::JisX0212 => {
            let euc: Vec<u8> = run.chunks(2).flat_map(|pair| std::iter::once(0x8f).chain(pair.iter().map(|b| b | 0x80))).collect();
            out.push_str(&EUC_JP.decode_without_bom_handling(&euc).0);
        }
        Charset::High(encoding) => {
            let high: Vec<u8> = run.iter().map(|b| b | 0x80).collect();
            out.push_str(&encoding.decode_without_bom_handling(&high).0);
        }
        Charset::Unknown => out.push(char::REPLACEMENT_CHARACTER),
    }
    rest
}

/// Text in an encoding given by name (Big5 is sent this way), from after its
/// `ESC % /`: how many bytes a character has, the length in two bytes, then the
/// name, 0x02 and the text. Returns what's after it.
fn extended_segment<'a>(bytes: &'a [u8], out: &mut String) -> &'a [u8] {
    let [_, m, l, segment @ ..] = bytes else { return &[] };
    let len = usize::from(m & 0x7f) * 128 + usize::from(l & 0x7f);
    let (segment, rest) = segment.split_at(len.min(segment.len()));
    let mut parts = segment.splitn(2, |b| *b == 0x02);
    let (name, text) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    match encoding_named(name) {
        _ if name.eq_ignore_ascii_case(b"big5-0") => big5(text, out),
        Some(encoding) => out.push_str(&encoding.decode_without_bom_handling(text).0),
        None => out.push(char::REPLACEMENT_CHARACTER),
    }
    rest
}

/// Where X's Big5 has letters that aren't in encoding_rs's (the web's, which has
/// Hong Kong's there): the first cell from 0xC6A1, and the letters from it on.
const BIG5_LETTERS: &[(usize, char, char)] = &[
    (0, 'ヾ', 'ヾ'),
    (1, 'ゝ', 'ゞ'),
    (3, '々', '々'),
    (4, 'ぁ', 'ん'),
    (87, 'ァ', 'ヶ'),
    (173, 'Д', 'Е'),
    (175, 'Ё', 'Ё'),
    (176, 'Ж', 'М'),
    (183, 'У', 'е'),
    (202, 'ё', 'ё'),
    (203, 'ж', 'я'),
    (229, '①', '⑩'),
    (239, '⑴', '⑽'),
];

/// Taiwan's Big5, as X has it.
fn big5(mut text: &[u8], out: &mut String) {
    while let Some(&lead) = text.first() {
        let (char, rest) = text.split_at(if lead < 0x80 { 1 } else { text.len().min(2) });
        text = rest;
        let letter = match *char {
            // 157 cells a row: 0x40-0x7e, then 0xa1-0xfe.
            [0xc6..=0xff, low @ (0x40..=0x7e | 0xa1..=0xfe)] => {
                let column = if low < 0x7f { low - 0x40 } else { low - 0xa1 + 63 };
                let cell = usize::from(lead - 0xc6) * 157 + usize::from(column);
                BIG5_LETTERS.iter().find_map(|&(first, from, to)| (from..=to).nth(cell.checked_sub(first + 63)?))
            }
            _ => None,
        };
        match letter {
            Some(letter) => out.push(letter),
            None => out.push_str(&BIG5.decode_without_bom_handling(char).0),
        }
    }
}

/// The encoding X calls `name`: `big5-0`, `koi8-r`, `microsoft-cp1251`.
fn encoding_named(name: &[u8]) -> Option<&'static Encoding> {
    let name = String::from_utf8_lossy(name).to_ascii_lowercase();
    let name = name.strip_suffix("-0").unwrap_or(&name);
    if name.starts_with("big5") {
        return Some(BIG5); // big5hkscs too
    }
    let name = name.strip_prefix("microsoft-").unwrap_or(name);
    Encoding::for_label(name.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Xlib makes of a text for an input method (`Xutf8TextListToTextProperty`
    /// with `XCompoundTextStyle`, as ibus does), in the locale named.
    const FROM_XLIB: &[(&str, &str, &[u8])] = &[
        ("en_US", "п", b"\x1b-L\xdf"),
        ("en_US", "é", b"\xe9"),
        ("en_US", "’", b"\x1b-F\xa2"),
        ("en_US", "ґ", b"\x1b%G\xd2\x91\x1b%@"),
        ("en_US", "п п’ґ", b"\x1b-L\xdf \xdf\x1b-F\xa2\x1b%G\xd2\x91\x1b%@"),
        ("en_US", "Привіт, café", b"\x1b-L\xbf\xe0\xd8\xd2\xf6\xe2, caf\x1b-A\xe9"),
        ("en_US", "東京 abc", b"\x1b$(BEl5~\x1b(B abc"),
        ("en_US", "é中é", b"\xe9\x1b$(BCf\xe9"),
        ("en_US", "ภาษาไทย x", b"\x1b%G\xe0\xb8\xa0\xe0\xb8\xb2\xe0\xb8\xa9\xe0\xb8\xb2\xe0\xb9\x84\xe0\xb8\x97\xe0\xb8\xa2\x1b%@ x"),
        ("en_US", "日本🙂語", b"\x1b$(BF|K\\\x1b%G\xf0\x9f\x99\x82\x1b%@8l"),
        ("en_US", "‾", b"\x1b(J~"),
        ("en_US", "ｦ", b"\x1b)I\xa6"),
        ("ja_JP", "п п’ґ", b"\x1b$(B'a\x1b(B \x1b$(B'a!G\x1b%G\xd2\x91\x1b%@"),
        ("zh_TW", "é中é", b"\xe9\x1b%/2\x80\x89big5-0\x02\xa4\xa4\xe9"),
        ("zh_TW", "п п’ґ", b"\x1b%/2\x80\x89big5-0\x02\xc7\xd8 \x1b%/2\x80\x8bbig5-0\x02\xc7\xd8\xa1\xa6\x1b%G\xd2\x91\x1b%@"),
    ];

    fn read(bytes: &[u8]) -> String {
        let Ok(text) = compound_text_to_utf8(bytes);
        text
    }

    #[test]
    fn what_xlib_sends() {
        for (locale, text, bytes) in FROM_XLIB {
            assert_eq!(read(bytes), *text, "in {locale}");
        }
    }

    #[test]
    fn the_whole_ukrainian_alphabet() {
        let alphabet = "абвгґдеєжзиіїйклмнопрстуфхцчшщьюяАБВГҐДЕЄЖЗИІЇЙКЛМНОПРСТУФХЦЧШЩЬЮЯ";
        for letter in alphabet.chars() {
            let letter = letter.to_string();
            let (high, _, missing) = ISO_8859_5.encode(&letter);
            // ISO 8859-5 has no ґ: that's sent as UTF-8.
            let bytes = if missing { utf8_to_compound_text(&letter) } else { [b"\x1b-L", &*high].concat() };
            assert_eq!(read(&bytes), letter);
        }
    }

    #[test]
    fn other_sets() {
        assert_eq!(read(b"\x1b$(A:\\8_PK"), "很高兴");
        assert_eq!(read(b"\x1b$(C3MCV"), "넌최");
        assert_eq!(read(b"\x1b-B\xa1\xa3"), "ĄŁ");
        assert_eq!(read(b"\x1b-T\xa1"), "ก");
        assert_eq!(read(b"\x1b%/1\x80\x88koi8-r\x02\xd0"), "п");
        // Right to left, and back.
        assert_eq!(read(b"\x9b2]\x1b-H\xe0\x9b]a"), "אa");
    }

    #[test]
    fn text_in_utf8() {
        for text in ["", "abc", "가나다", "п🙂\n"] {
            assert_eq!(read(&utf8_to_compound_text(text)), text);
            // Not compound text, but some input methods send it.
            assert_eq!(read(text.as_bytes()), text);
        }
    }

    /// An input method can send anything: reading it never panics, since that closes the app.
    #[test]
    fn broken_text_is_read_too() {
        assert_eq!(read(b"a\x1b$(Zxyb\x1b(Bc"), "a\u{fffd}c");
        assert_eq!(read(b"\x1b%/1\x80\x85nope\x02x"), "\u{fffd}x");
        assert_eq!(read(b"\x1b%G\xd0"), "\u{fffd}");
        for (_, _, bytes) in FROM_XLIB {
            for at in 0..bytes.len() {
                read(&bytes[..at]);
                read(&bytes[at..]);
                let mut changed = bytes.to_vec();
                for byte in 0..=u8::MAX {
                    changed[at] = byte;
                    read(&changed);
                }
            }
        }
    }
}
