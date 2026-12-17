//! NetEase YRC has absolute millisecond timestamps for each sung syllable.
//! Keep the full text intact for accessibility, selection and untimed views.
use crate::music::model::{LyricLine, LyricWord, Lyrics};

fn timing(tag: &str) -> Option<(u32, u32)> {
    let mut times = tag.split(',');
    let start: u32 = times.next()?.parse().ok()?;
    let duration: u32 = times.next()?.parse().ok()?;
    start.checked_add(duration)?;
    Some((start, duration))
}

fn line(raw: &str) -> Option<LyricLine> {
    let (head, mut rest) = raw.strip_prefix('[')?.split_once(']')?;
    let (start, _) = timing(head)?;
    let mut words = String::new();
    let mut syllables = Vec::new();
    let mut last = start;
    while !rest.is_empty() {
        let (tag, text) = rest.strip_prefix('(')?.split_once(')')?;
        let (at, duration) = timing(tag)?;
        if at < last {
            return None;
        }
        last = at;
        // Parentheses in sung text need not mark another timestamp.
        let end = text
            .match_indices('(')
            .find_map(|(i, _)| {
                let (tag, _) = text[i + 1..].split_once(')')?;
                timing(tag).map(|_| i)
            })
            .unwrap_or(text.len());
        let part = &text[..end];
        if !part.is_empty() {
            words.push_str(part);
            syllables.push(LyricWord {
                start_ms: f64::from(at),
                duration_ms: f64::from(duration),
                text: part.to_owned(),
            });
        }
        rest = &text[end..];
    }
    if words.trim().is_empty() {
        return None;
    }
    Some(LyricLine {
        start_ms: f64::from(start),
        words,
        syllables,
    })
}

pub(super) fn parse(text: &str) -> Option<Lyrics> {
    let mut lines = Vec::new();
    for raw in text.lines().map(str::trim) {
        if raw.starts_with('[') && raw.as_bytes().get(1).is_some_and(u8::is_ascii_digit) {
            // Don't silently omit a broken verse. Use ordinary LRC for the track instead.
            lines.push(line(raw)?);
        }
    }
    if lines.is_empty() {
        return None;
    }
    lines.sort_by(|a, b| a.start_ms.total_cmp(&b.start_ms));
    Some(Lyrics {
        synced: true,
        lines,
        provider: "网易云音乐".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_spaces_punctuation_and_absolute_times() {
        let song = parse("{\"t\":0}\n[3000,600](3000,300,0)你(3300,300,0)好\n[500,2000](550,600,0)blue (1150,900,0)sky (live)").unwrap();
        assert_eq!(song.lines[0].words, "blue sky (live)");
        assert_eq!(song.lines[1].words, "你好");
        assert_eq!(song.lines[1].syllables[1].start_ms, 3300.0);
        assert_eq!(song.lines[1].syllables[1].duration_ms, 300.0);
    }
    #[test]
    fn malformed_or_incomplete_timing_falls_back_to_lrc() {
        for input in [
            "",
            "[00:01.00]Verse",
            "[1,10](2,1,0)A(1,3,0)B",
            "[0,1](0,1,0)A\n[2,1]B",
        ] {
            assert!(parse(input).is_none());
        }
    }
}
