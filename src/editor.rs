use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};

/// The cursor is always a UTF-8 character boundary.
#[derive(Default)]
pub struct Editor {
    pub text: String,
    pub cursor: usize,
}
impl From<String> for Editor {
    fn from(text: String) -> Self {
        Self {
            cursor: text.len(),
            text,
        }
    }
}
impl Editor {
    pub fn edit(&mut self, key: KeyEvent) {
        let prev = self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = self.text[self.cursor..]
            .chars()
            .next()
            .map_or(self.cursor, |c| self.cursor + c.len_utf8());
        let ctrl = key.modifiers.contains(M::CONTROL);
        let alt = key.modifiers.contains(M::ALT);
        match key.code {
            K::Home => self.cursor = 0,
            K::End => self.cursor = self.text.len(),
            K::Left => self.cursor = prev,
            K::Right => self.cursor = next,
            K::Char('a') if ctrl => self.cursor = 0,
            K::Char('e') if ctrl => self.cursor = self.text.len(),
            K::Char('b') if ctrl => self.cursor = prev,
            K::Char('f') if ctrl => self.cursor = next,
            K::Char('k') if ctrl => self.text.truncate(self.cursor),
            K::Char('u') if ctrl => {
                self.text.clear();
                self.cursor = 0;
            }
            K::Char('d') if ctrl => {
                self.text.drain(self.cursor..next);
            }
            K::Delete => {
                self.text.drain(self.cursor..next);
            }
            K::Backspace | K::Char('h') if key.code == K::Backspace || ctrl => {
                self.text.drain(prev..self.cursor);
                self.cursor = prev;
            }
            K::Char('b') if alt => {
                let before =
                    self.text[..self.cursor].trim_end_matches(|c: char| !c.is_alphanumeric());
                self.cursor = before.trim_end_matches(char::is_alphanumeric).len();
            }
            K::Char('f') if alt => {
                let rest = self.text[self.cursor..]
                    .trim_start_matches(|c: char| !c.is_alphanumeric())
                    .trim_start_matches(char::is_alphanumeric);
                self.cursor = self.text.len() - rest.len();
            }
            K::Char(ch) if !ctrl && !alt && !ch.is_control() => {
                self.text.insert(self.cursor, ch);
                self.cursor += ch.len_utf8();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn emacs_edits_in_the_middle_of_unicode() {
        let mut e = Editor::from("夜 sky".to_owned());
        let mut press = |ch, mods| e.edit(KeyEvent::new(K::Char(ch), mods));
        press('a', M::CONTROL);
        press('f', M::CONTROL);
        press('星', M::NONE);
        press('e', M::CONTROL);
        press('b', M::ALT);
        press('k', M::CONTROL);
        press('a', M::CONTROL);
        press('d', M::CONTROL);
        assert_eq!(e.text, "星 ");
        assert_eq!(e.cursor, 0);
    }
}
