//! 外挂字幕解析(SRT / WebVTT / ASS / SSA)。

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

pub fn parse_subtitle(filename: &str, content: &str) -> Vec<SubtitleCue> {
    let lower = filename.to_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    let mut cues = match ext {
        "ass" | "ssa" => parse_ass(content),
        "vtt" => parse_vtt(content),
        "srt" => parse_srt(content),
        _ => {
            if content.trim_start().starts_with("WEBVTT") {
                parse_vtt(content)
            } else if content.contains("[Events]") {
                parse_ass(content)
            } else {
                parse_srt(content)
            }
        }
    };
    cues.retain(|c| c.end_ms > c.start_ms && !c.text.trim().is_empty());
    cues.sort_by_key(|c| (c.start_ms, c.end_ms));
    cues
}

pub fn active_text(cues: &[SubtitleCue], pos_ms: u64) -> Option<&str> {
    let idx = cues.partition_point(|c| c.start_ms <= pos_ms);
    if idx == 0 {
        return None;
    }
    // 从当前位置向前找最多几条重叠 cue(兼容少量时间轴重叠)
    for cue in cues[..idx].iter().rev().take(8) {
        if pos_ms < cue.end_ms && pos_ms >= cue.start_ms {
            return Some(cue.text.as_str());
        }
    }
    None
}

fn normalize_lines(content: &str) -> Vec<&str> {
    content
        .trim_start_matches('\u{feff}')
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .collect()
}

fn parse_clock(token: &str) -> Option<u64> {
    let token = token.trim();
    let (main, frac) = if let Some((a, b)) = token.rsplit_once(',') {
        (a, Some(b))
    } else if let Some((a, b)) = token.rsplit_once('.') {
        (a, Some(b))
    } else {
        (token, None)
    };
    let parts: Vec<&str> = main.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let mut values = [0u64; 3];
    if parts.len() == 2 {
        values[1] = parts[0].trim().parse().ok()?;
        values[2] = parts[1].trim().parse().ok()?;
    } else {
        values[0] = parts[0].trim().parse().ok()?;
        values[1] = parts[1].trim().parse().ok()?;
        values[2] = parts[2].trim().parse().ok()?;
    }
    let ms = match frac {
        Some(f) => {
            let digits: String = f.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() {
                0
            } else {
                let v: u64 = digits.parse().ok()?;
                match digits.len() {
                    1 => v * 100,
                    2 => v * 10,
                    3 => v,
                    _ => {
                        let s: String = digits.chars().take(3).collect();
                        s.parse().ok()?
                    }
                }
            }
        }
        None => 0,
    };
    Some(((values[0] * 60 + values[1]) * 60 + values[2]) * 1000 + ms)
}

fn parse_timing_line(line: &str) -> Option<(u64, u64)> {
    let (left, right) = line.split_once("-->")?;
    let start_token = left.split_whitespace().last()?;
    let end_token = right.split_whitespace().next()?;
    let start = parse_clock(start_token)?;
    let end = parse_clock(end_token)?;
    Some((start, end))
}

fn clean_text(lines: &[String]) -> String {
    lines
        .iter()
        .map(|l| clean_inline(l))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// 清理单行/多行字幕文本中的标签、转义与实体。
pub fn clean_subtitle_text(text: &str) -> String {
    clean_inline(text)
}

fn clean_inline(text: &str) -> String {
    // 去掉 ASS 覆盖标签 {...} 与简单 HTML 标签 <...>
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                for n in chars.by_ref() {
                    if n == '}' {
                        break;
                    }
                }
            }
            '<' => {
                // 仅当后续像标签时吞掉,否则保留尖括号文本
                let mut probe = String::new();
                let mut consumed = Vec::new();
                let mut closed = false;
                for n in chars.by_ref() {
                    consumed.push(n);
                    if n == '>' {
                        closed = true;
                        break;
                    }
                    probe.push(n);
                    if probe.len() > 32 {
                        break;
                    }
                }
                if closed && probe.chars().all(|ch| ch.is_ascii_alphanumeric() || "/= ._-:\"',#".contains(ch))
                {
                    // 视为标签,丢弃
                } else {
                    out.push('<');
                    out.extend(consumed);
                }
            }
            _ => out.push(c),
        }
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("\\N", "\n")
        .replace("\\n", "\n")
        .replace("\\h", " ");
    out.trim().to_string()
}

fn parse_srt(content: &str) -> Vec<SubtitleCue> {
    let lines = normalize_lines(content);
    let mut cues = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        if let Some((start, end)) = parse_timing_line(line) {
            i += 1;
            let mut text_lines = Vec::new();
            while i < lines.len() && !lines[i].trim().is_empty() && parse_timing_line(lines[i]).is_none() {
                text_lines.push(lines[i].to_string());
                i += 1;
            }
            let text = clean_text(&text_lines);
            if !text.is_empty() {
                cues.push(SubtitleCue {
                    start_ms: start,
                    end_ms: end,
                    text,
                });
            }
        } else {
            i += 1;
        }
    }
    cues
}

fn parse_vtt(content: &str) -> Vec<SubtitleCue> {
    let lines = normalize_lines(content);
    let mut cues = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("WEBVTT") || line.starts_with("NOTE") || line.starts_with("STYLE") || line.starts_with("REGION") {
            i += 1;
            continue;
        }
        if let Some((start, end)) = parse_timing_line(line) {
            i += 1;
            let mut text_lines = Vec::new();
            while i < lines.len() && !lines[i].trim().is_empty() && parse_timing_line(lines[i]).is_none() {
                text_lines.push(lines[i].to_string());
                i += 1;
            }
            let text = clean_text(&text_lines);
            if !text.is_empty() {
                cues.push(SubtitleCue {
                    start_ms: start,
                    end_ms: end,
                    text,
                });
            }
        } else {
            i += 1;
        }
    }
    cues
}

fn parse_ass(content: &str) -> Vec<SubtitleCue> {
    let lines = normalize_lines(content);
    let mut in_events = false;
    let mut start_idx = 1usize;
    let mut end_idx = 2usize;
    let mut text_idx = 9usize;
    let mut field_count = 10usize;
    let mut cues = Vec::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("[Events]") {
            in_events = true;
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_events = false;
            continue;
        }
        if !in_events {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Format:") {
            let fields: Vec<String> = rest
                .split(',')
                .map(|f| f.trim().to_ascii_lowercase())
                .collect();
            field_count = fields.len().max(1);
            if let Some(i) = fields.iter().position(|f| f == "start") {
                start_idx = i;
            }
            if let Some(i) = fields.iter().position(|f| f == "end") {
                end_idx = i;
            }
            if let Some(i) = fields.iter().position(|f| f == "text") {
                text_idx = i;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Dialogue:") {
            let parts: Vec<&str> = rest.splitn(field_count, ',').collect();
            if parts.len() <= text_idx.max(start_idx).max(end_idx) {
                continue;
            }
            let (Some(start), Some(end)) = (parse_clock(parts[start_idx]), parse_clock(parts[end_idx])) else {
                continue;
            };
            let raw_text = parts[text_idx];
            let text = clean_text(&[raw_text.replace("\\N", "\n").replace("\\n", "\n")]);
            if !text.is_empty() {
                cues.push(SubtitleCue {
                    start_ms: start,
                    end_ms: end,
                    text,
                });
            }
        }
    }
    cues
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_srt_with_tags_and_blank_lines() {
        let src = "1\r\n00:00:01,000 --> 00:00:03,500\r\n<i>Hello</i>\r\nWorld\r\n\r\n2\r\n00:00:04,000 --> 00:00:05,000\r\nSecond\r\n";
        let cues = parse_subtitle("a.srt", src);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1000);
        assert_eq!(cues[0].end_ms, 3500);
        assert_eq!(cues[0].text, "Hello\nWorld");
        assert_eq!(active_text(&cues, 2000), Some("Hello\nWorld"));
        assert_eq!(active_text(&cues, 3600), None);
        assert_eq!(active_text(&cues, 4500), Some("Second"));
    }

    #[test]
    fn parses_vtt_short_timestamps() {
        let src = "WEBVTT\n\n00:01.000 --> 00:02.500 align:start\n<v Bob>Hi</v>\n";
        let cues = parse_subtitle("a.vtt", src);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].start_ms, 1000);
        assert_eq!(cues[0].end_ms, 2500);
        assert_eq!(cues[0].text, "Hi");
    }

    #[test]
    fn parses_ass_dialogue() {
        let src = "[Script Info]\nTitle: x\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.50,0:00:04.00,Default,,0,0,0,,{\\an8}你好,世界\\N第二行\nComment: 0,0:00:05.00,0:00:06.00,Default,,0,0,0,,ignored\n";
        let cues = parse_subtitle("a.ass", src);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].start_ms, 1500);
        assert_eq!(cues[0].end_ms, 4000);
        assert_eq!(cues[0].text, "你好,世界\n第二行");
    }
}
