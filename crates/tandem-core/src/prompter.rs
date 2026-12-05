//! Teleprompter scripts: timed cues on the recording's own clock.
//!
//! A script is either an SRT file, whose timings are used as written, or plain text, which is
//! split into short lines and timed at a speaking rate. Both become the same list of cues, so
//! the prompter only ever deals with "this text, from here to there". Times are recorded time
//! (pauses excluded), so pausing the recording also holds the script.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

const NANOS_PER_SEC: i64 = 1_000_000_000;
const NANOS_PER_MS: i64 = 1_000_000;

/// Plain-text lines are cut to about this many words, so a line reads at a glance.
const MAX_WORDS: usize = 12;
/// Sentences up to this long stay on one line rather than being split in two.
const MAX_SENTENCE_WORDS: usize = 16;
/// No line is shown for less than this, however short.
const MIN_LINE_NANOS: i64 = 1_200 * NANOS_PER_MS;
/// Breath after a sentence, and the longer one after a paragraph, folded into the line's time.
const SENTENCE_PAUSE_NANOS: i64 = 300 * NANOS_PER_MS;
const PARAGRAPH_PAUSE_NANOS: i64 = 900 * NANOS_PER_MS;
/// "Previous" within this long of a line's start goes to the line before; later, it restarts it.
pub const RESTART_GRACE_NANOS: i64 = 1_500 * NANOS_PER_MS;

pub const MIN_WPM: u32 = 60;
pub const MAX_WPM: u32 = 300;
pub const DEFAULT_WPM: u32 = 150;

/// One line of the script and when to show it, on the recording's clock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Cue {
    #[ts(type = "number")]
    pub start_nanos: i64,
    #[ts(type = "number")]
    pub end_nanos: i64,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ScriptFormat {
    /// Timed subtitles, used as written.
    Srt,
    /// Plain text, timed at a words-per-minute rate.
    Text,
}

/// A parsed script: cues in time order, none overlapping, none empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Script {
    pub format: ScriptFormat,
    pub cues: Vec<Cue>,
}

impl Script {
    /// End of the last cue.
    pub fn duration_nanos(&self) -> i64 {
        self.cues.last().map_or(0, |c| c.end_nanos)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScriptError {
    #[error("The script is empty.")]
    Empty,
    #[error("This looks like a subtitle file, but no line in it has a readable time (expected 00:00:01,000 --> 00:00:04,000).")]
    NoTimedLines,
}

/// Parse a script, deciding by its content whether it is SRT or plain text.
pub fn parse(text: &str, wpm: u32) -> Result<Script, ScriptError> {
    let text = normalize(text);
    if text.trim().is_empty() {
        return Err(ScriptError::Empty);
    }
    if text.lines().any(|l| parse_timing(l).is_some()) {
        let cues = parse_srt(&text);
        if cues.is_empty() {
            return Err(ScriptError::NoTimedLines);
        }
        Ok(Script { format: ScriptFormat::Srt, cues })
    } else if text.contains("-->") {
        Err(ScriptError::NoTimedLines)
    } else {
        Ok(Script { format: ScriptFormat::Text, cues: cues_from_text(&text, wpm) })
    }
}

/// Drop a byte-order mark and make every line break a plain `\n`.
fn normalize(text: &str) -> String {
    text.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n")
}

// ── SRT ──────────────────────────────────────────────────────────────────────────────────

/// Read SRT leniently: blocks may lack their number or the blank line between them, times may
/// use `.` or `,` and omit the hours, and styling tags are dropped. Cues come back sorted, with
/// overlaps trimmed so only one line is ever current.
fn parse_srt(text: &str) -> Vec<Cue> {
    let lines: Vec<&str> = text.lines().collect();
    let mut cues: Vec<Cue> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some((start, end)) = parse_timing(lines[i]) else {
            i += 1;
            continue;
        };
        i += 1;
        let mut body: Vec<String> = Vec::new();
        while i < lines.len() && !lines[i].trim().is_empty() && parse_timing(lines[i]).is_none() {
            body.push(strip_tags(lines[i]).trim().to_string());
            i += 1;
        }
        // Without a blank line between blocks, the next block's number reads as text.
        if i < lines.len() && parse_timing(lines[i]).is_some() && body.last().is_some_and(|l| is_index(l)) {
            body.pop();
        }
        let text = body.into_iter().filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
        if !text.is_empty() {
            cues.push(Cue { start_nanos: start, end_nanos: end, text });
        }
    }
    cues.sort_by_key(|c| c.start_nanos);
    let starts: Vec<i64> = cues.iter().map(|c| c.start_nanos).collect();
    for (k, cue) in cues.iter_mut().enumerate() {
        if cue.end_nanos <= cue.start_nanos {
            cue.end_nanos = cue.start_nanos + speaking_nanos(word_count(&cue.text), DEFAULT_WPM).max(MIN_LINE_NANOS);
        }
        if let Some(&next) = starts.get(k + 1) {
            cue.end_nanos = cue.end_nanos.min(next);
        }
    }
    cues.retain(|c| c.end_nanos > c.start_nanos);
    cues
}

fn is_index(line: &str) -> bool {
    !line.is_empty() && line.chars().all(|c| c.is_ascii_digit())
}

/// `00:00:01,000 --> 00:00:04,500`, optionally followed by position settings.
fn parse_timing(line: &str) -> Option<(i64, i64)> {
    let (a, b) = line.split_once("-->")?;
    let start = parse_time(a.trim())?;
    let end = parse_time(b.split_whitespace().next()?)?;
    Some((start, end))
}

/// `HH:MM:SS,mmm`, `HH:MM:SS.mmm` or `MM:SS,mmm`; the fraction may have 1–3 digits.
fn parse_time(s: &str) -> Option<i64> {
    let (clock, frac) = match s.find([',', '.']) {
        Some(p) => (&s[..p], &s[p + 1..]),
        None => (s, ""),
    };
    let parts: Vec<&str> = clock.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let mut secs: i64 = 0;
    for p in &parts {
        if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        secs = secs * 60 + p.parse::<i64>().ok()?;
    }
    if frac.len() > 3 || !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let ms = if frac.is_empty() { 0 } else { format!("{frac:0<3}").parse::<i64>().ok()? };
    Some(secs * NANOS_PER_SEC + ms * NANOS_PER_MS)
}

/// Remove `<i>`, `<font …>` and `{\an8}`-style tags.
fn strip_tags(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut skip_until: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(close) = skip_until {
            if c == close {
                skip_until = None;
            }
            continue;
        }
        match c {
            '<' if chars.peek().is_some_and(|n| n.is_ascii_alphabetic() || *n == '/') => skip_until = Some('>'),
            '{' if chars.peek() == Some(&'\\') => skip_until = Some('}'),
            _ => out.push(c),
        }
    }
    out
}

// ── Plain text ───────────────────────────────────────────────────────────────────────────

/// Split plain text into lines of a sentence or less and time them back to back.
/// Every line break starts a new line; a blank line also adds a longer pause.
pub fn cues_from_text(text: &str, wpm: u32) -> Vec<Cue> {
    let wpm = wpm.clamp(MIN_WPM, MAX_WPM);
    let mut pieces: Vec<(String, i64)> = Vec::new(); // text, pause after
    for paragraph in text.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
        let start = pieces.len();
        for line in paragraph.lines().map(str::trim).filter(|l| !l.is_empty()) {
            for sentence in sentences(line) {
                let words: Vec<&str> = sentence.split_whitespace().collect();
                let chunks = chunk(&words);
                let last = chunks.len().saturating_sub(1);
                for (k, c) in chunks.into_iter().enumerate() {
                    pieces.push((c, if k == last { SENTENCE_PAUSE_NANOS } else { 0 }));
                }
            }
        }
        if pieces.len() > start {
            pieces.last_mut().unwrap().1 = PARAGRAPH_PAUSE_NANOS;
        }
    }
    let mut t = 0;
    pieces
        .into_iter()
        .map(|(text, pause)| {
            let d = (speaking_nanos(word_count(&text), wpm) + pause).max(MIN_LINE_NANOS);
            let cue = Cue { start_nanos: t, end_nanos: t + d, text };
            t += d;
            cue
        })
        .collect()
}

/// Split after `.`, `!`, `?` or `…` (and any closing quotes or brackets) followed by a space.
fn sentences(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut from = 0;
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    for (k, &(_, c)) in chars.iter().enumerate() {
        if !matches!(c, '.' | '!' | '?' | '…') {
            continue;
        }
        let mut j = k + 1;
        while j < chars.len() && matches!(chars[j].1, '"' | '\'' | '”' | '’' | ')' | ']' | '.' | '!' | '?') {
            j += 1;
        }
        if j < chars.len() && chars[j].1.is_whitespace() {
            let end = chars[j].0;
            let s = line[from..end].trim();
            if !s.is_empty() {
                out.push(s);
            }
            from = end;
        }
    }
    let rest = line[from..].trim();
    if !rest.is_empty() {
        out.push(rest);
    }
    out
}

/// A sentence up to `MAX_SENTENCE_WORDS` stays whole; a longer one is cut into even chunks
/// of at most `MAX_WORDS`, so no line is left with one stray word.
fn chunk(words: &[&str]) -> Vec<String> {
    if words.len() <= MAX_SENTENCE_WORDS {
        return vec![words.join(" ")];
    }
    let n = words.len().div_ceil(MAX_WORDS);
    let base = words.len() / n;
    let extra = words.len() % n;
    let mut out = Vec::with_capacity(n);
    let mut at = 0;
    for k in 0..n {
        let len = base + usize::from(k < extra);
        out.push(words[at..at + len].join(" "));
        at += len;
    }
    out
}

fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

fn speaking_nanos(words: usize, wpm: u32) -> i64 {
    (words as i64 * 60 * NANOS_PER_SEC) / wpm.max(1) as i64
}

// ── Following along ──────────────────────────────────────────────────────────────────────

/// Index of the cue showing at `t`, if any.
pub fn current(cues: &[Cue], t: i64) -> Option<usize> {
    let k = cues.partition_point(|c| c.start_nanos <= t);
    (k > 0 && t < cues[k - 1].end_nanos).then(|| k - 1)
}

/// Script time to jump to for the next line: the start of the line after the current one, or
/// of the upcoming line when between lines. None at the end.
pub fn next_start(cues: &[Cue], t: i64) -> Option<i64> {
    let k = cues.partition_point(|c| c.start_nanos <= t);
    cues.get(k).map(|c| c.start_nanos)
}

/// Script time to jump to for the previous line: restart the current line if it has been
/// showing for a moment, otherwise the start of the line before.
pub fn previous_start(cues: &[Cue], t: i64) -> Option<i64> {
    let k = cues.partition_point(|c| c.start_nanos <= t);
    let last = cues.get(k.checked_sub(1)?)?;
    let showing = t < last.end_nanos;
    if !showing || t - last.start_nanos > RESTART_GRACE_NANOS {
        // Between lines, or well into one: back to the start of that line.
        return Some(last.start_nanos);
    }
    Some(cues[k.saturating_sub(2)].start_nanos)
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = NANOS_PER_SEC;
    const MS: i64 = NANOS_PER_MS;

    fn cue(a: i64, b: i64, t: &str) -> Cue {
        Cue { start_nanos: a, end_nanos: b, text: t.into() }
    }

    #[test]
    fn reads_a_well_formed_srt() {
        let s = parse("1\n00:00:01,000 --> 00:00:03,500\nHello there.\n\n2\n00:00:04,000 --> 00:00:06,000\nSecond line\nwraps here\n", 150).unwrap();
        assert_eq!(s.format, ScriptFormat::Srt);
        assert_eq!(s.cues, vec![cue(S, 3 * S + 500 * MS, "Hello there."), cue(4 * S, 6 * S, "Second line\nwraps here")]);
        assert_eq!(s.duration_nanos(), 6 * S);
    }

    #[test]
    fn reads_messy_srt() {
        // BOM, CRLF, dots, no hours, short fractions, no numbers, no blank line, tags, position.
        let text = "\u{feff}1\r\n00:01.5 --> 00:03.25 X1:10 X2:20\r\n<i>Tagged</i> {\\an8}line\r\n2\r\n00:00:04,000 --> 00:00:05,000\r\nNext\r\n";
        let s = parse(text, 150).unwrap();
        assert_eq!(s.cues, vec![cue(1500 * MS, 3250 * MS, "Tagged line"), cue(4 * S, 5 * S, "Next")]);
    }

    #[test]
    fn srt_cues_are_sorted_and_never_overlap() {
        let text = "00:00:05,000 --> 00:00:07,000\nB\n\n00:00:01,000 --> 00:00:06,000\nA\n\n00:00:08,000 --> 00:00:08,000\nC\n";
        let s = parse(text, 150).unwrap();
        assert_eq!(s.cues[0], cue(S, 5 * S, "A"));
        assert_eq!(s.cues[1], cue(5 * S, 7 * S, "B"));
        // A zero-length cue gets a readable length instead of vanishing.
        assert_eq!(s.cues[2].start_nanos, 8 * S);
        assert!(s.cues[2].end_nanos - s.cues[2].start_nanos >= MIN_LINE_NANOS);
    }

    #[test]
    fn empty_srt_cues_are_dropped_and_unreadable_srt_is_an_error() {
        let s = parse("00:00:01,000 --> 00:00:02,000\n\n00:00:03,000 --> 00:00:04,000\nKept\n", 150).unwrap();
        assert_eq!(s.cues, vec![cue(3 * S, 4 * S, "Kept")]);
        assert_eq!(parse("1\nabc --> def\nText\n", 150), Err(ScriptError::NoTimedLines));
        assert_eq!(parse("  \n\n", 150), Err(ScriptError::Empty));
    }

    #[test]
    fn plain_text_becomes_back_to_back_lines() {
        let s = parse("Hi there. How are you?\nFine!\n\nNew paragraph here", 120).unwrap();
        assert_eq!(s.format, ScriptFormat::Text);
        let texts: Vec<&str> = s.cues.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["Hi there.", "How are you?", "Fine!", "New paragraph here"]);
        for w in s.cues.windows(2) {
            assert_eq!(w[0].end_nanos, w[1].start_nanos);
        }
        assert_eq!(s.cues[0].start_nanos, 0);
        // Three words at 120 wpm is 1.5 s, plus the sentence pause.
        assert_eq!(s.cues[1].end_nanos - s.cues[1].start_nanos, 1500 * MS + SENTENCE_PAUSE_NANOS);
        // The last line of a paragraph gets the longer pause; short lines get the minimum.
        assert_eq!(s.cues[2].end_nanos - s.cues[2].start_nanos, (500 * MS + PARAGRAPH_PAUSE_NANOS).max(MIN_LINE_NANOS));
    }

    #[test]
    fn long_sentences_are_cut_evenly() {
        let words: Vec<String> = (1..=25).map(|n| format!("w{n}")).collect();
        let cues = cues_from_text(&words.join(" "), 150);
        let lens: Vec<usize> = cues.iter().map(|c| word_count(&c.text)).collect();
        assert_eq!(lens, [9, 8, 8]);
        // A sentence of 16 words stays whole.
        let words: Vec<String> = (1..=16).map(|n| format!("w{n}")).collect();
        assert_eq!(cues_from_text(&words.join(" "), 150).len(), 1);
    }

    #[test]
    fn abbreviations_and_quotes_split_sensibly() {
        assert_eq!(sentences("He said \"stop.\" Then left... Fine"), ["He said \"stop.\"", "Then left...", "Fine"]);
        assert_eq!(sentences("Version 1.5 is out."), ["Version 1.5 is out."]);
    }

    #[test]
    fn speaking_rate_is_clamped() {
        let slow = cues_from_text("one two three four five six", 1);
        let floor = cues_from_text("one two three four five six", MIN_WPM);
        assert_eq!(slow, floor);
    }

    #[test]
    fn following_along() {
        let cues = vec![cue(S, 3 * S, "a"), cue(3 * S, 5 * S, "b"), cue(7 * S, 9 * S, "c")];
        assert_eq!(current(&cues, 0), None);
        assert_eq!(current(&cues, S), Some(0));
        assert_eq!(current(&cues, 3 * S), Some(1));
        assert_eq!(current(&cues, 6 * S), None);
        assert_eq!(current(&cues, 9 * S), None);

        assert_eq!(next_start(&cues, 0), Some(S));
        assert_eq!(next_start(&cues, 2 * S), Some(3 * S));
        assert_eq!(next_start(&cues, 6 * S), Some(7 * S));
        assert_eq!(next_start(&cues, 8 * S), None);

        assert_eq!(previous_start(&cues, 0), None);
        // Just started "b": go to "a". Well into "b": restart it.
        assert_eq!(previous_start(&cues, 3 * S + 500 * MS), Some(S));
        assert_eq!(previous_start(&cues, 4 * S + 600 * MS), Some(3 * S));
        // In the gap after "b": back to "b". Just into the first line: stay on it.
        assert_eq!(previous_start(&cues, 6 * S), Some(3 * S));
        assert_eq!(previous_start(&cues, S + 100 * MS), Some(S));
    }
}
