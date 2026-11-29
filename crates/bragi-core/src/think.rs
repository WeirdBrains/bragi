//! Reasoning written inline as `<think>…</think>` (Qwen3, DeepSeek-R1 and similar models served
//! without a reasoning parser), split out of the answer text client-side.
//!
//! Only a block that opens the answer counts (leading whitespace allowed): a model that writes
//! about `<think>` tags later in its answer keeps them. A tag split between stream pieces is
//! held back until it is whole, so none of it flashes in the answer.

/// A piece of the stream once split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Reasoning(String),
    Text(String),
}

const OPEN: &str = "<think>";
const CLOSE: &str = "</think>";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Nothing decided yet: the answer may still open with `<think>`.
    Start,
    /// Inside the block.
    Inside,
    /// Just after `</think>`: the blank lines before the answer are dropped.
    Closed,
    /// Plain answer text from here on.
    After,
}

/// Streaming splitter. Feed it text pieces with [`push`](Self::push), then call
/// [`finish`](Self::finish) once the stream ends.
#[derive(Debug, Clone)]
pub struct ThinkSplit {
    state: State,
    held: String,
}

impl Default for ThinkSplit {
    fn default() -> Self {
        Self::new()
    }
}

impl ThinkSplit {
    pub fn new() -> Self {
        Self { state: State::Start, held: String::new() }
    }

    /// A splitter for text that continues an answer already shown: no block can open it.
    pub fn continuing() -> Self {
        Self { state: State::After, held: String::new() }
    }

    pub fn push(&mut self, piece: &str) -> Vec<Piece> {
        let mut out = Vec::new();
        self.held.push_str(piece);
        loop {
            match self.state {
                State::Start => {
                    let trimmed = self.held.trim_start();
                    if let Some(rest) = trimmed.strip_prefix(OPEN) {
                        self.held = rest.to_string();
                        self.state = State::Inside;
                        continue;
                    }
                    if OPEN.starts_with(trimmed) {
                        // Only whitespace or part of the tag so far.
                        return out;
                    }
                    self.state = State::After;
                }
                State::Inside => {
                    if let Some(at) = self.held.find(CLOSE) {
                        let reasoning = self.held[..at].to_string();
                        self.held = self.held[at + CLOSE.len()..].to_string();
                        push(&mut out, Piece::Reasoning(reasoning));
                        self.state = State::Closed;
                        continue;
                    }
                    let keep = partial_tail(&self.held, CLOSE);
                    let emit: String = self.held.drain(..self.held.len() - keep).collect();
                    push(&mut out, Piece::Reasoning(emit));
                    return out;
                }
                State::Closed => {
                    let trimmed = self.held.trim_start();
                    if trimmed.is_empty() {
                        self.held.clear();
                        return out;
                    }
                    self.held = trimmed.to_string();
                    self.state = State::After;
                }
                State::After => {
                    let t = std::mem::take(&mut self.held);
                    push(&mut out, Piece::Text(t));
                    return out;
                }
            }
        }
    }

    /// What was held back when the stream ends: an unclosed block is all reasoning.
    pub fn finish(&mut self) -> Vec<Piece> {
        let t = std::mem::take(&mut self.held);
        let mut out = Vec::new();
        match self.state {
            State::Inside => push(&mut out, Piece::Reasoning(t)),
            State::Start | State::After => push(&mut out, Piece::Text(t)),
            State::Closed => {}
        }
        self.state = State::After;
        out
    }
}

fn push(out: &mut Vec<Piece>, p: Piece) {
    match &p {
        Piece::Reasoning(t) | Piece::Text(t) if t.is_empty() => {}
        _ => out.push(p),
    }
}

/// The length of the longest end of `s` that could be the start of `tag`.
fn partial_tail(s: &str, tag: &str) -> usize {
    (1..tag.len().min(s.len() + 1)).rev().find(|&n| s.is_char_boundary(s.len() - n) && tag.starts_with(&s[s.len() - n..])).unwrap_or(0)
}

/// Splits a whole text into `(reasoning, answer)`. For messages saved with the tags in them.
pub fn split(text: &str) -> (String, String) {
    let mut s = ThinkSplit::new();
    let mut pieces = s.push(text);
    pieces.extend(s.finish());
    let (mut reasoning, mut answer) = (String::new(), String::new());
    for p in pieces {
        match p {
            Piece::Reasoning(t) => reasoning.push_str(&t),
            Piece::Text(t) => answer.push_str(&t),
        }
    }
    (reasoning, answer)
}

/// The Thinking section's title, the same in every shell: `Thinking… 4s` while the model reasons
/// (`done` false), `Thought for 4s` after.
pub fn label(elapsed_ms: u64, done: bool) -> String {
    let secs = elapsed_ms / 1000;
    let time = if secs >= 60 { format!("{}m {:02}s", secs / 60, secs % 60) } else { format!("{secs}s") };
    match (done, secs) {
        (false, 0) => "Thinking…".into(),
        (false, _) => format!("Thinking… {time}"),
        (true, 0) => "Thought for a moment".into(),
        (true, _) => format!("Thought for {time}"),
    }
}

/// Adds a stream's reasoning to what a message already holds (a continued answer that reasoned
/// again), as a new paragraph.
pub fn append(kept: &mut String, more: &str) {
    if more.is_empty() {
        return;
    }
    if !kept.is_empty() && !kept.ends_with("\n\n") && !more.starts_with('\n') {
        kept.push_str(if kept.ends_with('\n') { "\n" } else { "\n\n" });
    }
    kept.push_str(more);
}

/// The longest headline a folded Thinking section shows, in characters.
pub const HEADLINE_CHARS: usize = 96;

/// The one line a folded Thinking section shows after its time: the provider's own summary of
/// the reasoning when it sent one, else the reasoning's first line (a model's "Let me work out
/// …"). Markdown marks are dropped and long lines end in `…`. `None` when there is nothing to show.
/// Only the folded title uses it: unfolding always shows the whole reasoning.
pub fn headline(summary: Option<&str>, reasoning: &str) -> Option<String> {
    let source = summary.filter(|s| !s.trim().is_empty()).unwrap_or(reasoning);
    let line = source.lines().map(plain_line).find(|l| !l.is_empty())?;
    let line = line.trim_end_matches(':').trim_end();
    if line.chars().count() <= HEADLINE_CHARS {
        return Some(line.to_string());
    }
    let cut: String = line.chars().take(HEADLINE_CHARS - 1).collect();
    // End on a word when one ends near the cut.
    let cut = match cut.rfind(' ') {
        Some(at) if at > cut.len() * 2 / 3 => cut[..at].to_string(),
        _ => cut,
    };
    Some(format!("{}…", cut.trim_end()))
}

/// One Markdown line as plain text: no heading, quote or list marks, no emphasis or code ticks.
fn plain_line(line: &str) -> String {
    let mut l = line.trim();
    l = l.trim_start_matches('#').trim_start();
    l = l.trim_start_matches('>').trim_start();
    for mark in ["- ", "* ", "+ "] {
        if let Some(rest) = l.strip_prefix(mark) {
            l = rest.trim_start();
        }
    }
    let digits = l.chars().take_while(char::is_ascii_digit).count();
    if digits > 0
        && let Some(rest) = l[digits..].strip_prefix(['.', ')'])
    {
        l = rest.trim_start();
    }
    l.chars().filter(|c| !matches!(c, '*' | '_' | '`')).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How much reasoning one page of a long Thinking section holds, in bytes (about a screenful).
pub const PAGE_BYTES: usize = 4096;

/// Splits reasoning into pages of about `max` bytes, each ending on a paragraph (or else a line,
/// or a char) boundary, so a shell parses and lays out a long Thinking section a page at a time
/// and keeps the pages it already drew. A page never splits a fenced code block unless that block
/// alone is longer than a page. The pages joined are the reasoning, byte for byte.
pub fn pages(text: &str, max: usize) -> Vec<&str> {
    let max = max.max(64);
    let mut out = Vec::new();
    let mut rest = text;
    while rest.len() > max {
        let window = &rest[..floor_char(rest, max)];
        let cut = paragraph_cut(window).or_else(|| window.rfind('\n').map(|i| i + 1)).filter(|&c| c > 0).unwrap_or(window.len());
        out.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    if !rest.is_empty() || out.is_empty() {
        out.push(rest);
    }
    out
}

/// The end of the last blank line in `window` that is outside a fenced code block.
fn paragraph_cut(window: &str) -> Option<usize> {
    let mut fenced = false;
    let mut best = None;
    let mut at = 0;
    for line in window.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fenced = !fenced;
        }
        at += line.len();
        if !fenced && line.trim().is_empty() && line.ends_with('\n') && at < window.len() {
            best = Some(at);
        }
    }
    best
}

fn floor_char(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(pieces: &[&str]) -> (String, String) {
        let mut s = ThinkSplit::new();
        let mut all: Vec<Piece> = pieces.iter().flat_map(|p| s.push(p)).collect();
        all.extend(s.finish());
        let (mut r, mut t) = (String::new(), String::new());
        for p in all {
            match p {
                Piece::Reasoning(x) => r.push_str(&x),
                Piece::Text(x) => t.push_str(&x),
            }
        }
        (r, t)
    }

    #[test]
    fn a_leading_block_is_reasoning() {
        assert_eq!(run(&["<think>hm, 17*23</think>\n\n391"]), ("hm, 17*23".into(), "391".into()));
    }

    #[test]
    fn tags_split_between_pieces() {
        let pieces = ["\n<", "thi", "nk>\nlet me ", "see</", "thi", "nk", ">", "\n\n", "The ", "answer"];
        assert_eq!(run(&pieces), ("\nlet me see".into(), "The answer".into()));
    }

    #[test]
    fn every_split_point_gives_the_same_result() {
        let whole = "<think>é ü 中</think>\n\nanswer with </think> and <think> inside";
        let want = split(whole);
        assert_eq!(want, ("é ü 中".into(), "answer with </think> and <think> inside".into()));
        for (i, _) in whole.char_indices() {
            assert_eq!(run(&[&whole[..i], &whole[i..]]), want, "split at {i}");
        }
    }

    #[test]
    fn text_without_a_block_passes_through() {
        assert_eq!(run(&["Hello ", "<think> is a tag"]), (String::new(), "Hello <think> is a tag".into()));
        assert_eq!(run(&["<thin", "g>"]), (String::new(), "<thing>".into()));
        assert_eq!(run(&["  "]), (String::new(), "  ".into()));
    }

    #[test]
    fn an_unclosed_block_is_reasoning() {
        assert_eq!(run(&["<think>still going", " </thi"]), ("still going </thi".into(), String::new()));
    }

    #[test]
    fn reasoning_streams_before_the_close() {
        let mut s = ThinkSplit::new();
        assert_eq!(s.push("<think>one "), vec![Piece::Reasoning("one ".into())]);
        assert_eq!(s.push("two</"), vec![Piece::Reasoning("two".into())]);
        assert_eq!(s.push("think>Hi"), vec![Piece::Text("Hi".into())]);
    }

    #[test]
    fn a_continuation_never_opens_a_block() {
        let mut s = ThinkSplit::continuing();
        assert_eq!(s.push("<think>x</think>"), vec![Piece::Text("<think>x</think>".into())]);
    }

    #[test]
    fn appending_starts_a_paragraph() {
        let mut k = String::new();
        append(&mut k, "one");
        append(&mut k, "");
        assert_eq!(k, "one");
        append(&mut k, "two");
        assert_eq!(k, "one\n\ntwo");
        append(&mut k, "\nthree");
        assert_eq!(k, "one\n\ntwo\nthree");
    }

    #[test]
    fn headlines() {
        assert_eq!(headline(None, ""), None);
        assert_eq!(headline(None, "\n\n  "), None);
        assert_eq!(
            headline(None, "Here's a thinking process to check 391:\n\n1. **Goal:** x").as_deref(),
            Some("Here's a thinking process to check 391")
        );
        assert_eq!(headline(None, "## **Plan**\nmore").as_deref(), Some("Plan"));
        assert_eq!(headline(None, "1.  **Understand the Goal:** prime?").as_deref(), Some("Understand the Goal: prime?"));
        // The provider's summary wins over the reasoning.
        assert_eq!(headline(Some("Checked divisors up to 19"), "long text").as_deref(), Some("Checked divisors up to 19"));
        assert_eq!(headline(Some("  "), "the reasoning").as_deref(), Some("the reasoning"));
        let long = "word ".repeat(60);
        let h = headline(None, &long).unwrap();
        assert!(h.ends_with('…') && h.chars().count() <= HEADLINE_CHARS, "{h}");
        assert!(!h.contains("wor…"), "ends on a word: {h}");
    }

    #[test]
    fn pages_join_back_and_end_on_paragraphs() {
        assert_eq!(pages("", 100), vec![""]);
        assert_eq!(pages("short", 100), vec!["short"]);
        let text: String = (0..300).map(|i| format!("Step {i}: é ü 中 check the next divisor.\n\n")).collect();
        let p = pages(&text, 512);
        assert!(p.len() > 10);
        assert_eq!(p.concat(), text);
        for page in &p[..p.len() - 1] {
            assert!(page.len() <= 512 && page.ends_with("\n\n"), "{page:?}");
        }
        // No blank lines and no newlines at all: still split, still whole.
        let flat = "é".repeat(5000);
        let p = pages(&flat, 300);
        assert_eq!(p.concat(), flat);
        assert!(p.iter().all(|x| x.len() <= 300));
    }

    #[test]
    fn pages_keep_a_fence_together() {
        let text = format!("intro\n\n```\n{}```\n\nafter\n\nmore", "code line\n\n".repeat(20));
        let p = pages(&text, 200);
        assert_eq!(p.concat(), text);
        // The first cut is the blank line before the fence, not one inside it.
        assert_eq!(p[0], "intro\n\n");
    }

    #[test]
    fn labels() {
        assert_eq!(label(300, false), "Thinking…");
        assert_eq!(label(4200, false), "Thinking… 4s");
        assert_eq!(label(400, true), "Thought for a moment");
        assert_eq!(label(65_000, true), "Thought for 1m 05s");
    }
}
