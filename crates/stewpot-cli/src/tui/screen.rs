//! Painting: finished lines go to the terminal's normal scrollback, and a small live area below
//! them is redrawn in place. Scrolling, searching and copying stay the terminal's job.

use std::io::{self, Write};

use super::text::{width, Line, Theme};

/// The live lines, the cursor, whether it is shown, and the window width.
type Frame = (Vec<Line>, (usize, usize), bool, usize);

pub struct Screen<W: Write> {
    out: W,
    theme: Theme,
    /// Widths of the live lines on the screen, and where the cursor is among them.
    drawn: Vec<usize>,
    cursor: usize,
    last: Option<Frame>,
}

impl<W: Write> Screen<W> {
    pub fn new(out: W, theme: Theme) -> Self {
        Screen { out, theme, drawn: vec![], cursor: 0, last: None }
    }

    /// Use other colours from now on. What was printed for good stays as it is.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.last = None;
    }

    /// Print `done` for good, then draw `live` with the cursor at (row, column) in it, if it is shown.
    pub fn draw(&mut self, done: &[Line], live: Vec<Line>, cursor: (usize, usize), show: bool, cols: usize) -> io::Result<()> {
        let frame = (live, cursor, show, cols);
        if done.is_empty() && self.last.as_ref() == Some(&frame) {
            return Ok(());
        }
        // Terminals rewrap what is on the screen when they get narrower, so a line may take
        // several rows now.
        let up: usize = self.drawn.iter().take(self.cursor).map(|w| w.div_ceil(cols.max(1)).max(1)).sum();
        let mut s = String::from("\x1b[?2026h\x1b[?25l\r");
        if up > 0 {
            s.push_str(&format!("\x1b[{up}A"));
        }
        s.push_str("\x1b[J");
        for l in done {
            s.push_str(&self.theme.paint(l));
            s.push_str("\r\n");
        }
        let (live, (row, col), ..) = &frame;
        for (i, l) in live.iter().enumerate() {
            if i > 0 {
                s.push_str("\r\n");
            }
            s.push_str(&self.theme.paint(l));
        }
        let below = live.len().saturating_sub(1).saturating_sub(*row);
        if below > 0 {
            s.push_str(&format!("\x1b[{below}A"));
        }
        s.push('\r');
        if *col > 0 {
            s.push_str(&format!("\x1b[{col}C"));
        }
        s.push_str(if show { "\x1b[?25h\x1b[?2026l" } else { "\x1b[?2026l" });
        self.out.write_all(s.as_bytes())?;
        self.out.flush()?;
        self.drawn = live.iter().map(|l| width(l)).collect();
        self.cursor = *row;
        self.last = Some(frame);
        Ok(())
    }

    /// Write a control sequence that does not move the cursor.
    pub fn send(&mut self, s: &str) -> io::Result<()> {
        self.out.write_all(s.as_bytes())?;
        self.out.flush()
    }
}
