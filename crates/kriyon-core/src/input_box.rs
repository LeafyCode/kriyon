//! Claude Code's [Input box] on a session's screen: whether someone has
//! typed in it. The [PTY daemon] runs it on its own screen, so the host can
//! hold a [Remote device]'s whole message while the person at the computer is
//! halfway through one of their own (ADR-0063's note on half-typed text).
//!
//! Learned from Claude Code 2.1.337's screen: the box is a row that opens
//! with `❯` (and a no-break space) between two full-width rules of `─`; a
//! longer message adds rows under it, indented two columns. Empty, the box
//! shows a hint drawn dim (`❯ Try "fix lint errors"`); typed or pasted text
//! is drawn plain. So a box holds typed text when any of its text, past the
//! `❯`, is not dim. A screen with no box (a dialog shows, or a full-screen
//! program runs) has nothing typed in one.

use crate::cli_dialog::ScreenRows;

/// The glyph the box's rules are drawn with.
const BOX_RULE: char = '─';

/// The prompt marks the box opens with: `❯` now, `>` in older versions.
const PROMPT_MARKS: [char; 2] = ['❯', '>'];

/// `!` opens the box in shell mode: the person typed it.
const SHELL_MARK: char = '!';

/// How many rows of a box are looked at: a long message scrolls inside it.
const MAX_BOX_ROWS: u16 = 40;

/// Whether `row` is one of the box's rules: drawn from the first column, and
/// most of the screen's width.
fn is_rule(screen: &impl ScreenRows, row: u16) -> bool {
    if !screen.starts_with(row, BOX_RULE) {
        return false;
    }
    let (_, cols) = screen.size();
    let text = screen.text(row);
    let rule = text.chars().take_while(|c| *c == BOX_RULE).count();
    rule * 2 >= usize::from(cols)
}

/// Whether `screen`'s [Input box] holds text someone typed (or pasted): the
/// lowest box on the screen, if it shows one.
pub fn input_box_typed(screen: &impl ScreenRows) -> bool {
    let (rows, _) = screen.size();
    // The lowest rule with a box row right above it closes the box.
    let Some(bottom) = (1..rows)
        .rev()
        .find(|row| is_rule(screen, *row) && !is_rule(screen, row - 1))
    else {
        return false;
    };
    let lowest = bottom.saturating_sub(MAX_BOX_ROWS);
    let Some(top) = (lowest..bottom).rev().find(|row| is_rule(screen, *row)) else {
        return false;
    };
    let first = top + 1;
    let opening = screen.text(first);
    let mut marks = opening.chars();
    match marks.next() {
        Some(SHELL_MARK) => return true,
        Some(mark) if PROMPT_MARKS.contains(&mark) => {}
        _ => return false,
    }
    // Past the mark and its space, then every row under it.
    let typed_after = |row: u16, skip: usize| {
        screen
            .bright_text(row)
            .chars()
            .skip(skip)
            .any(|c| !c.is_whitespace())
    };
    typed_after(first, 2) || (first + 1..bottom).any(|row| typed_after(row, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screen as rows of text, with the columns drawn dim in each.
    struct Drawn {
        rows: Vec<String>,
        dim: Vec<std::ops::Range<usize>>,
        cols: u16,
    }

    impl ScreenRows for Drawn {
        fn size(&self) -> (u16, u16) {
            (u16::try_from(self.rows.len()).expect("small"), self.cols)
        }
        fn starts_with(&self, row: u16, glyph: char) -> bool {
            self.rows[usize::from(row)].starts_with(glyph)
        }
        fn filled(&self, row: u16) -> bool {
            !self.rows[usize::from(row)].trim().is_empty()
        }
        fn text(&self, row: u16) -> String {
            self.rows[usize::from(row)].clone()
        }
        fn bright_text(&self, row: u16) -> String {
            let dim = &self.dim[usize::from(row)];
            self.rows[usize::from(row)]
                .chars()
                .enumerate()
                .map(|(col, c)| if dim.contains(&col) { ' ' } else { c })
                .collect()
        }
        fn each_formatted(&self, _: u16, _: u16, _: &mut dyn FnMut(&[u8])) {}
    }

    const COLS: u16 = 100;

    fn rule() -> String {
        BOX_RULE.to_string().repeat(usize::from(COLS))
    }

    /// Claude Code's screen as captured (2.1.337, 100 columns): a banner,
    /// the box with `rows` in it (`(text, dim from column)`), the footer.
    fn screen(rows: &[(&str, Option<usize>)]) -> Drawn {
        let mut drawn = Drawn {
            rows: vec![
                " ▐▛███▛█   Claude Code v2.1.337".into(),
                String::new(),
                "                         ◐ medium · /effort".into(),
                rule(),
            ],
            dim: vec![0..0; 4],
            cols: COLS,
        };
        for (text, dim_from) in rows {
            drawn.rows.push((*text).to_string());
            drawn
                .dim
                .push(dim_from.map_or(0..0, |from| from..usize::MAX));
        }
        drawn.rows.push(rule());
        drawn.rows.push("  Opus 5.5".into());
        drawn
            .rows
            .push("  ⏵⏵ auto mode on (shift+tab to cycle)".into());
        drawn.dim.extend([0..0, 0..0, 0..0]);
        drawn
    }

    #[test]
    fn an_empty_box_shows_its_hint_dim_and_holds_nothing_typed() {
        let empty = screen(&[("❯\u{a0}Try \"fix lint errors\"", Some(2))]);
        assert!(!input_box_typed(&empty));
        let cleared = screen(&[("❯\u{a0}Try \"edit <filepath> to…\"", Some(2))]);
        assert!(!input_box_typed(&cleared));
    }

    #[test]
    fn text_typed_in_the_box_is_drawn_plain_and_counts() {
        let typed = screen(&[("❯ hello there half typed", None)]);
        assert!(input_box_typed(&typed));
    }

    #[test]
    fn a_pasted_message_on_several_rows_counts() {
        let pasted = screen(&[
            ("❯ first pasted line", None),
            ("  second pasted line", None),
        ]);
        assert!(input_box_typed(&pasted));
        // Typed only on a row under the first.
        let below = screen(&[("❯ ", None), ("  more", None)]);
        assert!(input_box_typed(&below));
    }

    #[test]
    fn shell_mode_is_typed_and_an_older_mark_is_read_too() {
        assert!(input_box_typed(&screen(&[("! ", None)])));
        assert!(input_box_typed(&screen(&[("> fix it", None)])));
        assert!(!input_box_typed(&screen(&[("> Try \"x\"", Some(2))])));
    }

    #[test]
    fn a_screen_without_a_box_holds_nothing_typed() {
        // A dialog: rules of `▔`, no box.
        let dialog = Drawn {
            rows: vec![
                "▔".repeat(100),
                " Do you want to proceed?".into(),
                " ❯ 1. Yes".into(),
                " Esc to cancel".into(),
            ],
            dim: vec![0..0; 4],
            cols: COLS,
        };
        assert!(!input_box_typed(&dialog));
        // A short rule quoted in Claude's reply is not the box.
        let quoted = Drawn {
            rows: vec!["──────".into(), "❯ looks typed".into(), "──────".into()],
            dim: vec![0..0; 3],
            cols: COLS,
        };
        assert!(!input_box_typed(&quoted));
    }
}
