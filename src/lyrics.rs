pub struct LyricLine {
    pub text: String,
    pub start_ms: u64,
}

pub struct Lyrics {
    pub lines: Vec<LyricLine>,
    pub timed: bool,
}

impl Lyrics {
    pub fn plain(text: &str) -> Option<Self> {
        Self::new(
            text.trim_start_matches('\u{feff}')
                .lines()
                .map(|text| LyricLine {
                    text: text.to_owned(),
                    start_ms: 0,
                })
                .collect(),
            false,
        )
    }

    pub fn lrc(text: &str) -> Option<Self> {
        let mut lines = Vec::new();
        let mut offset = 0i64;
        for mut line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
            if let Some(value) = line
                .strip_prefix("[offset:")
                .and_then(|s| s.strip_suffix(']'))
            {
                offset = value.trim().parse().unwrap_or(offset);
                continue;
            }
            let mut timestamps = Vec::new();
            while let Some((tag, rest)) = line.strip_prefix('[').and_then(|s| s.split_once(']')) {
                let Some(start_ms) = lrc_time(tag) else { break };
                timestamps.push(start_ms);
                line = rest.trim_start();
            }
            lines.extend(timestamps.into_iter().map(|start_ms| LyricLine {
                text: line.to_owned(),
                start_ms,
            }));
        }
        for line in &mut lines {
            line.start_ms = line.start_ms.saturating_add_signed(offset.saturating_neg());
        }
        Self::new(lines, true)
    }

    pub fn new(mut lines: Vec<LyricLine>, timed: bool) -> Option<Self> {
        // Keep newline and escape sequences out of a single terminal row.
        for line in &mut lines {
            line.text.retain(|ch| !ch.is_control());
        }
        if lines.iter().all(|line| line.text.trim().is_empty()) {
            return None;
        }
        if timed {
            lines.sort_by_key(|line| line.start_ms);
        }
        Some(Self { lines, timed })
    }

    pub fn active_line(&self, position: f64) -> Option<usize> {
        if !self.timed {
            return None;
        }
        self.lines
            .partition_point(|line| line.start_ms as f64 / 1000.0 <= position)
            .checked_sub(1)
    }
}

fn lrc_time(tag: &str) -> Option<u64> {
    let (minutes, time) = tag.split_once(':')?;
    let (seconds, fraction) = time.split_once('.').unwrap_or((time, ""));
    let minutes: u64 = minutes.parse().ok()?;
    let seconds: u64 = seconds.parse().ok()?;
    if seconds >= 60 || !fraction.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let millis = fraction
        .bytes()
        .take(3)
        .zip([100, 10, 1])
        .map(|(digit, weight)| u64::from(digit - b'0') * weight)
        .sum::<u64>();
    minutes
        .checked_mul(60_000)?
        .checked_add(seconds * 1000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeking_to_a_fractional_timestamp_highlights_the_line() {
        let lyrics = Lyrics::lrc("[00:01.001]A").unwrap();
        assert_eq!(lyrics.active_line(1.001), Some(0));
    }

    #[test]
    fn lrc_follows_timestamps_in_either_direction() {
        let lyrics =
            Lyrics::lrc("\u{feff}[ar:Demo]\n[00:05.2][00:09.24]A\n[00:01.205]B\n[offset:+100]")
                .unwrap();
        assert_eq!(lyrics.active_line(1.104), None);
        assert_eq!(lyrics.active_line(1.105), Some(0));
        assert_eq!(lyrics.active_line(9.15), Some(2));
        assert_eq!(lyrics.lines[2].text, "A");
        assert_eq!(lyrics.lines[2].start_ms, 9140);
        assert_eq!(lyrics.active_line(5.11), Some(1));
        assert!(Lyrics::lrc("[00:02.1]").is_none());
        assert_eq!(Lyrics::plain("A\nB").unwrap().active_line(100.0), None);
    }
}
