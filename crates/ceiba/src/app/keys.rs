//! Turns a key press into the bytes a terminal program expects.

use ceiba_core::Agent;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The bytes of `key` for a pane of `agent`; Codex reads ctrl-enter as its own sequence.
pub fn encode_terminal_key(key: KeyEvent, agent: Agent) -> Option<Vec<u8>> {
    if agent == Agent::Codex && key.code == KeyCode::Enter && key.modifiers == KeyModifiers::CONTROL
    {
        return Some(b"\x1b[13;5u".to_vec());
    }
    encode_key(key)
}

/// The xterm bytes of a key press.
pub fn encode_key(key: KeyEvent) -> Option<Vec<u8>> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let bytes = match key.code {
        KeyCode::Char(c) => {
            let mut out = Vec::new();
            if alt {
                out.push(0x1b);
            }
            let upper = c.to_ascii_uppercase();
            if ctrl && upper.is_ascii() && (0x40..=0x5f).contains(&(upper as u8)) {
                out.push((upper as u8) & 0x1f);
            } else {
                let mut buffer = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
            }
            out
        }
        KeyCode::F(n) => match n {
            1 => b"\x1bOP".to_vec(),
            2 => b"\x1bOQ".to_vec(),
            3 => b"\x1bOR".to_vec(),
            4 => b"\x1bOS".to_vec(),
            5 => b"\x1b[15~".to_vec(),
            6 => b"\x1b[17~".to_vec(),
            7 => b"\x1b[18~".to_vec(),
            8 => b"\x1b[19~".to_vec(),
            9 => b"\x1b[20~".to_vec(),
            10 => b"\x1b[21~".to_vec(),
            11 => b"\x1b[23~".to_vec(),
            12 => b"\x1b[24~".to_vec(),
            _ => return None,
        },
        KeyCode::Enter
            if key
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
        {
            vec![b'\n']
        }
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Tab => vec![b'\t'],
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => b"\x1b[A".to_vec(),
        KeyCode::Down => b"\x1b[B".to_vec(),
        KeyCode::Right => b"\x1b[C".to_vec(),
        KeyCode::Left => b"\x1b[D".to_vec(),
        KeyCode::Home => b"\x1b[H".to_vec(),
        KeyCode::End => b"\x1b[F".to_vec(),
        KeyCode::PageUp => b"\x1b[5~".to_vec(),
        KeyCode::PageDown => b"\x1b[6~".to_vec(),
        KeyCode::Delete => b"\x1b[3~".to_vec(),
        _ => return None,
    };
    Some(bytes)
}

/// The QWERTY letter on the key that types each Korean 2-beolsik jamo.
const BEOLSIK: [(char, char); 26] = [
    ('ㅂ', 'q'),
    ('ㅈ', 'w'),
    ('ㄷ', 'e'),
    ('ㄱ', 'r'),
    ('ㅅ', 't'),
    ('ㅛ', 'y'),
    ('ㅕ', 'u'),
    ('ㅑ', 'i'),
    ('ㅐ', 'o'),
    ('ㅔ', 'p'),
    ('ㅁ', 'a'),
    ('ㄴ', 's'),
    ('ㅇ', 'd'),
    ('ㄹ', 'f'),
    ('ㅎ', 'g'),
    ('ㅗ', 'h'),
    ('ㅓ', 'j'),
    ('ㅏ', 'k'),
    ('ㅣ', 'l'),
    ('ㅋ', 'z'),
    ('ㅌ', 'x'),
    ('ㅊ', 'c'),
    ('ㅍ', 'v'),
    ('ㅠ', 'b'),
    ('ㅜ', 'n'),
    ('ㅡ', 'm'),
];

/// Turns a key typed with a Korean input source or Caps Lock into the shortcut letter on the same key; text fields do not use it.
pub fn shortcut(key: KeyEvent) -> KeyEvent {
    let KeyCode::Char(c) = key.code else {
        return key;
    };
    let letter = BEOLSIK
        .iter()
        .find(|(jamo, _)| *jamo == c)
        .map_or(c.to_ascii_lowercase(), |(_, letter)| *letter);
    KeyEvent::new(KeyCode::Char(letter), key.modifiers)
}

/// The links in `text`, newest (lowest on the screen) first and each once.
pub fn links_in(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for line in text.lines().rev() {
        let mut rest = line;
        let mut row = Vec::new();
        while let Some(start) = ["https://", "http://"]
            .iter()
            .filter_map(|scheme| rest.find(scheme))
            .min()
        {
            let tail = &rest[start..];
            let end = tail
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`'))
                .unwrap_or(tail.len());
            let link = tail[..end].trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '!', '?']);
            if link.len() > "https://".len() {
                row.push(link.to_string());
            }
            rest = &tail[end..];
        }
        for link in row {
            if !found.contains(&link) {
                found.push(link);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn keys_become_xterm_bytes() {
        let none = KeyModifiers::NONE;
        assert_eq!(
            encode_key(key(KeyCode::Char('a'), none)),
            Some(b"a".to_vec())
        );
        assert_eq!(
            encode_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some(vec![3])
        );
        assert_eq!(
            encode_key(key(KeyCode::Char('b'), KeyModifiers::ALT)),
            Some(b"\x1bb".to_vec())
        );
        assert_eq!(
            encode_key(key(KeyCode::Char('한'), none)),
            Some("한".as_bytes().to_vec())
        );
        assert_eq!(encode_key(key(KeyCode::Enter, none)), Some(b"\r".to_vec()));
        assert_eq!(
            encode_key(key(KeyCode::Enter, KeyModifiers::SHIFT)),
            Some(b"\n".to_vec())
        );
        assert_eq!(encode_key(key(KeyCode::Up, none)), Some(b"\x1b[A".to_vec()));
        assert_eq!(
            encode_key(key(KeyCode::F(5), none)),
            Some(b"\x1b[15~".to_vec())
        );
        assert_eq!(encode_key(key(KeyCode::F(13), none)), None);
    }

    #[test]
    fn codex_gets_its_own_ctrl_enter() {
        let ctrl_enter = key(KeyCode::Enter, KeyModifiers::CONTROL);
        assert_eq!(
            encode_terminal_key(ctrl_enter, Agent::Codex),
            Some(b"\x1b[13;5u".to_vec())
        );
        assert_eq!(
            encode_terminal_key(ctrl_enter, Agent::Claude),
            Some(b"\r".to_vec())
        );
    }

    #[test]
    fn links_come_newest_first_once_and_without_trailing_marks() {
        let screen = "see https://a.example/x.\nthen (https://b.example/y) and https://a.example/x\nnone here";
        assert_eq!(
            links_in(screen),
            ["https://b.example/y", "https://a.example/x"]
        );
        assert!(links_in("http:// nothing").is_empty());
    }

    #[test]
    fn a_korean_jamo_or_a_capital_is_the_shortcut_on_the_same_key() {
        let none = KeyModifiers::NONE;
        let code = |c| shortcut(key(KeyCode::Char(c), none)).code;
        assert_eq!(code('ㅜ'), KeyCode::Char('n'));
        assert_eq!(code('ㄱ'), KeyCode::Char('r'));
        assert_eq!(code('ㅕ'), KeyCode::Char('u'));
        assert_eq!(code('N'), KeyCode::Char('n'));
        assert_eq!(code('/'), KeyCode::Char('/'));
        assert_eq!(code('한'), KeyCode::Char('한'));
        assert_eq!(shortcut(key(KeyCode::Enter, none)).code, KeyCode::Enter);
        let ctrl = shortcut(key(KeyCode::Char('ㅊ'), KeyModifiers::CONTROL));
        assert_eq!(ctrl, key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    }
}
