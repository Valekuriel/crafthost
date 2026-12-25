//! MOTD help for the server list editor.
//!
//! `server.properties` stores a two-line MOTD as one property line with `\n`
//! escapes. This module owns that conversion, the game's 59-character line
//! limit, and the section-sign formatting used by the chat renderer.
//!
//! The preview itself lives in `ui::server_identity`; everything here is pure
//! and tested without a window.

use std::path::Path;

use crate::minecraft::{PropLine, Properties};

/// Minecraft shows at most 59 characters on each MOTD line. Formatting codes
/// (`§` plus one character) do not use a visible slot.
pub const LINE_LIMIT: usize = 59;

/// The colour used before the first colour code. This is the standard chat
/// grey, not the brighter app text colour.
pub const DEFAULT_RGB: [u8; 3] = [170, 170, 170];

/// Four short examples. The button replaces the whole editor draft; Save still
/// decides what reaches server.properties.
pub const EXAMPLES: &[(&str, &str)] = &[
    (
        "Amber",
        "§6Welcome to §fMy Server\n§7Survival · Friendly · Everyone",
    ),
    ("Two lines", "§eLine one\n§bLine two"),
    ("Formats", "§lBold §r§nUnderline §r§oItalic"),
    ("Plain", "A Minecraft server"),
];

/// One run of text with the style that applies after its formatting codes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub color: [u8; 3],
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub obfuscated: bool,
}

/// The 16 colour codes from the game's palette.
pub fn color(code: char) -> Option<[u8; 3]> {
    let rgb = match code.to_ascii_lowercase() {
        '0' => [0, 0, 0],
        '1' => [0, 0, 170],
        '2' => [0, 170, 0],
        '3' => [0, 170, 170],
        '4' => [170, 0, 0],
        '5' => [170, 0, 170],
        '6' => [255, 170, 0],
        '7' => [170, 170, 170],
        '8' => [85, 85, 85],
        '9' => [85, 85, 255],
        'a' => [85, 255, 85],
        'b' => [85, 255, 255],
        'c' => [255, 85, 85],
        'd' => [255, 85, 255],
        'e' => [255, 255, 85],
        'f' => [255, 255, 255],
        _ => return None,
    };
    Some(rgb)
}

fn is_format(code: char) -> bool {
    matches!(code.to_ascii_lowercase(), 'k' | 'l' | 'm' | 'n' | 'o' | 'r')
}

/// Split a MOTD into the two lines the game can show. Extra lines are kept in
/// the value but are not part of the preview.
pub fn first_two_lines(value: &str) -> (String, String) {
    let mut lines = value.lines();
    let first = lines.next().unwrap_or("").to_string();
    let second = lines.next().unwrap_or("").to_string();
    (first, second)
}

/// Visible characters on one line, not counting `§` and its code character.
pub fn visible_len(line: &str) -> usize {
    let mut chars = line.chars();
    let mut visible = 0;
    while let Some(ch) = chars.next() {
        if ch == '§' {
            match chars.next() {
                Some(code) if color(code).is_some() || is_format(code) => {}
                Some(_) => visible += 2,
                None => visible += 1,
            }
        } else {
            visible += 1;
        }
    }
    visible
}

/// The warnings shown under the editor. Only the first two lines are checked
/// because the game cannot show more.
pub fn warnings(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lines: Vec<&str> = value.lines().collect();
    for (index, line) in lines.iter().take(2).enumerate() {
        let length = visible_len(line);
        if length > LINE_LIMIT {
            out.push(format!(
                "Line {} is {length} characters. Minecraft shows {LINE_LIMIT} characters per line.",
                index + 1
            ));
        }
    }
    if lines.len() > 2 {
        out.push("Minecraft shows only the first two lines.".to_string());
    }
    out
}

/// Parse one line into coloured, formatted runs. Unknown codes stay visible as
/// literal text, so a typo cannot silently change the MOTD.
pub fn spans(line: &str) -> Vec<Span> {
    #[derive(Clone)]
    struct Style {
        color: [u8; 3],
        bold: bool,
        italic: bool,
        underline: bool,
        strike: bool,
        obfuscated: bool,
    }
    impl Default for Style {
        fn default() -> Self {
            Self {
                color: DEFAULT_RGB,
                bold: false,
                italic: false,
                underline: false,
                strike: false,
                obfuscated: false,
            }
        }
    }
    impl Style {
        fn reset_formats(&mut self) {
            self.bold = false;
            self.italic = false;
            self.underline = false;
            self.strike = false;
            self.obfuscated = false;
        }
    }

    let mut out = Vec::new();
    let mut style = Style::default();
    let mut buffer = String::new();
    let mut chars = line.chars();
    let flush = |buffer: &mut String, style: &Style, out: &mut Vec<Span>| {
        if buffer.is_empty() {
            return;
        }
        out.push(Span {
            text: std::mem::take(buffer),
            color: style.color,
            bold: style.bold,
            italic: style.italic,
            underline: style.underline,
            strike: style.strike,
            obfuscated: style.obfuscated,
        });
    };
    while let Some(ch) = chars.next() {
        if ch != '§' {
            buffer.push(ch);
            continue;
        }
        let Some(code) = chars.next() else {
            buffer.push('§');
            break;
        };
        if let Some(rgb) = color(code) {
            flush(&mut buffer, &style, &mut out);
            style.color = rgb;
            style.reset_formats();
        } else if is_format(code) {
            flush(&mut buffer, &style, &mut out);
            match code.to_ascii_lowercase() {
                'k' => style.obfuscated = true,
                'l' => style.bold = true,
                'm' => style.strike = true,
                'n' => style.underline = true,
                'o' => style.italic = true,
                'r' => style = Style::default(),
                _ => {}
            }
        } else {
            buffer.push('§');
            buffer.push(code);
        }
    }
    flush(&mut buffer, &style, &mut out);
    out
}

/// A deterministic stand-in for the game's obfuscated text. It keeps spaces
/// and character count, so the preview has the same footprint.
pub fn obfuscated(text: &str) -> String {
    const GLYPHS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789#$%&?";
    text.chars()
        .enumerate()
        .map(|(index, ch)| {
            if ch.is_whitespace() {
                ch
            } else {
                GLYPHS[(index * 31 + ch as usize * 7) % GLYPHS.len()] as char
            }
        })
        .collect()
}

/// Insert `§code` at the caret and return the new caret position in characters.
pub fn insert_code(text: &mut String, code: char, cursor: Option<usize>) -> usize {
    if color(code).is_none() && !is_format(code) {
        return cursor.unwrap_or(text.chars().count());
    }
    let count = text.chars().count();
    let index = cursor.unwrap_or(count).min(count);
    let byte = text
        .char_indices()
        .nth(index)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len());
    text.insert_str(byte, &format!("§{code}"));
    index + 2
}

/// Convert the editor's real newlines into the one-line property form. A
/// literal backslash is escaped too, so the value survives a save and load.
pub fn encode(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out
}

/// Read the property form back into the editor. Java property escapes such as
/// `\:` (Minecraft writes `Hello\: world`) are decoded; unknown escapes stay
/// literal.
pub fn decode(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(':') => out.push(':'),
            Some('=') => out.push('='),
            Some('#') => out.push('#'),
            Some('!') => out.push('!'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Parse the terminal editor's single-line form. The two MOTD lines are
/// separated by the two characters `\n`; the same `§` codes are allowed. A
/// third line is refused here, because the game can only show two.
pub fn from_editor_line(input: &str) -> Result<String, String> {
    let value = decode(input);
    if value.lines().count() > 2 {
        return Err("The MOTD can have two lines. Use one \\n between them.".to_string());
    }
    Ok(value)
}

/// Write only the MOTD into server.properties, keeping every other key and
/// comment in the file. This is shared by the desktop Save MOTD button and the
/// terminal editor. A malformed file with more than one `motd` key is reduced
/// to one key; every other key and the file order stay as they were.
pub fn save_to(dir: &Path, value: &str) -> Result<(), String> {
    let mut props = Properties::load(dir);
    props.set("motd", encode(value));
    let mut seen = false;
    props.lines.retain(|line| match line {
        PropLine::Entry(key, _) if key == "motd" => {
            if seen {
                false
            } else {
                seen = true;
                true
            }
        }
        _ => true,
    });
    props
        .save(dir)
        .map_err(|error| format!("Could not write server.properties: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "crafthost-motd-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn formatting_codes_do_not_count_as_visible_characters() {
        assert_eq!(visible_len("§6Hello §lWorld"), 11);
        assert_eq!(visible_len("§kObfuscated"), 10);
        assert_eq!(visible_len("plain"), 5);
        assert_eq!(visible_len("§x"), 2, "an unknown code stays visible");
        assert_eq!(visible_len("§"), 1);
    }

    #[test]
    fn a_line_over_the_game_limit_warns() {
        let short = "a".repeat(LINE_LIMIT);
        let long = "a".repeat(LINE_LIMIT + 1);
        assert!(warnings(&short).is_empty());
        assert!(warnings(&long)[0].contains("60 characters"));
        assert!(warnings(&format!("{short}\n{short}\nthird"))
            .iter()
            .any(|warning| warning.contains("first two lines")));
    }

    #[test]
    fn colours_and_formats_produce_runs_and_colour_resets_formats() {
        let spans = spans("§6Gold §lBold §rPlain");
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].color, [255, 170, 0]);
        assert!(!spans[0].bold);
        assert!(spans[1].bold);
        assert_eq!(spans[2].color, DEFAULT_RGB);
        assert!(!spans[2].bold);
        assert_eq!(spans[2].text, "Plain");
    }

    #[test]
    fn unknown_codes_are_shown_literally() {
        let spans = spans("§ztext");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].text, "§ztext");
    }

    #[test]
    fn a_newline_survives_the_property_round_trip_on_one_line() {
        let value = "Line one\nLine two";
        let encoded = encode(value);
        assert_eq!(encoded, "Line one\\nLine two");
        assert_eq!(decode(&encoded), value);
        assert_eq!(decode(&encode("back\\slash")), "back\\slash");
        assert_eq!(decode("Hello\\: world"), "Hello: world");
        assert_eq!(decode("a\\=b\\#c\\!d"), "a=b#c!d");
        assert_eq!(decode("keep\\q"), "keep\\q");
        assert_eq!(
            first_two_lines(value),
            ("Line one".into(), "Line two".into())
        );
    }

    #[test]
    fn saving_writes_only_the_motd_and_keeps_comments() {
        let dir = scratch("save");
        fs::write(
            dir.join("server.properties"),
            "# hand written\nmotd=old\nmax-players=8\n",
        )
        .unwrap();
        save_to(&dir, "§6Hello\n§7second").unwrap();
        let text = fs::read_to_string(dir.join("server.properties")).unwrap();
        assert!(text.contains("# hand written"));
        assert!(text.contains("motd=§6Hello\\n§7second"), "{text}");
        assert!(text.contains("max-players=8"));
        assert_eq!(
            Properties::load(&dir).get_or("motd", ""),
            "§6Hello\\n§7second"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_terminal_line_round_trips_two_lines_and_formats() {
        let value = "§6Hello\n§lWorld";
        let input = encode(value);
        assert_eq!(input, "§6Hello\\n§lWorld");
        assert_eq!(from_editor_line(&input).unwrap(), value);
        assert_eq!(
            from_editor_line("A Minecraft server").unwrap(),
            "A Minecraft server"
        );
        assert_eq!(from_editor_line("").unwrap(), "");
        assert!(from_editor_line("one\\ntwo\\nthree")
            .unwrap_err()
            .contains("two lines"));
    }

    #[test]
    fn saving_keeps_the_exact_order_and_adds_a_missing_key() {
        let dir = scratch("order");
        fs::write(
            dir.join("server.properties"),
            "# hand written\nmax-players=8\nonline-mode=false\n",
        )
        .unwrap();
        save_to(&dir, "§6Hello\n§7World").unwrap();
        let text = fs::read_to_string(dir.join("server.properties")).unwrap();
        assert_eq!(
            text,
            "# hand written\nmax-players=8\nonline-mode=false\nmotd=§6Hello\\n§7World\n"
        );
        assert_eq!(text.matches("motd=").count(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn saving_replaces_one_key_even_when_the_file_has_a_duplicate() {
        let dir = scratch("duplicate");
        fs::write(
            dir.join("server.properties"),
            "motd=old\nmax-players=8\nmotd=stale\n",
        )
        .unwrap();
        save_to(&dir, "new").unwrap();
        let text = fs::read_to_string(dir.join("server.properties")).unwrap();
        assert_eq!(text.matches("motd=").count(), 1, "{text}");
        assert_eq!(text, "motd=new\nmax-players=8\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_save_error_is_reported() {
        let dir = scratch("error");
        let file = dir.join("not-a-folder");
        fs::write(&file, "x").unwrap();
        let error = save_to(&file, "hello").unwrap_err();
        assert!(error.contains("server.properties"), "{error}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_code_is_inserted_at_the_caret_and_moves_it() {
        let mut text = "Héllo".to_string();
        let cursor = insert_code(&mut text, '6', Some(2));
        assert_eq!(text, "Hé§6llo");
        assert_eq!(cursor, 4);
        assert_eq!(insert_code(&mut text, 'z', Some(cursor)), 4);
        assert!(!text.contains("§z"));
    }
}
