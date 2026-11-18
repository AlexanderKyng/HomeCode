const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;
const MAX_LINE_LENGTH: usize = 2000;
const MAX_BYTES: usize = 50 * 1024;

pub fn normalize(line: &str) -> &str {
    let trimmed_cr = line.strip_suffix('\r').unwrap_or(line);
    trimmed_cr.trim_end_matches(|c: char| c.is_whitespace())
}

pub fn hash_line(line: &str) -> String {
    let input = normalize(line);
    let mut h = FNV_OFFSET;
    for unit in input.encode_utf16() {
        h ^= u32::from(unit);
        h = h.wrapping_mul(FNV_PRIME);
    }
    to_base36_trunc6(h)
}

fn to_base36_trunc6(mut num: u32) -> String {
    if num == 0 {
        return "0".to_string();
    }
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut buf = Vec::with_capacity(8);
    while num > 0 {
        buf.push(DIGITS[(num % 36) as usize]);
        num /= 36;
    }
    buf.reverse();
    let s = String::from_utf8(buf).unwrap_or_default();
    s.chars().take(6).collect()
}

pub struct HashedOutput {
    pub output: String,
    pub total_lines: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
}

pub fn format_hashed_lines(text: &str, offset: usize) -> HashedOutput {
    let offset = offset.max(1);
    let lines: Vec<&str> = text.split('\n').collect();
    let total_lines = lines.len();
    let mut formatted_lines = Vec::new();
    let mut bytes = 0usize;
    let mut truncated = false;

    for (idx, raw_line) in lines.iter().enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let line_number = offset + idx;
        let (display, clean) = if line.chars().count() > MAX_LINE_LENGTH {
            let prefix: String = line.chars().take(MAX_LINE_LENGTH).collect();
            let suffix = format!("... (line truncated to {MAX_LINE_LENGTH} chars)");
            (format!("{prefix}{suffix}"), prefix)
        } else {
            (line.to_string(), line.to_string())
        };
        let hash = hash_line(&clean);
        let entry = format!("{line_number}|{hash}| {display}");
        let entry_bytes = entry.len() + usize::from(!formatted_lines.is_empty());
        if bytes + entry_bytes > MAX_BYTES && !formatted_lines.is_empty() {
            truncated = true;
            break;
        }
        formatted_lines.push(entry);
        bytes += entry_bytes;
    }

    let last = if formatted_lines.is_empty() {
        offset.saturating_sub(1)
    } else {
        offset + formatted_lines.len() - 1
    };
    let next_offset = truncated.then_some(last + 1);

    let mut output = format!("<content>\n{}", formatted_lines.join("\n"));
    if let Some(next) = next_offset {
        output.push_str(&format!(
            "\n\n(Output capped at 50 KB. Showing lines {offset}-{last}. Use offset={next} to continue.)"
        ));
    } else {
        output.push_str(&format!("\n\n(End of file - total {total_lines} lines)"));
    }
    output.push_str("\n</content>");

    HashedOutput {
        output,
        total_lines,
        truncated,
        next_offset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_line_matches_fnv1a_base36_semantics() {
        let h1 = hash_line("fn main() {   ");
        let h2 = hash_line("fn main() {\r");
        assert_eq!(h1, h2);
        assert!(!h1.is_empty() && h1.len() <= 6);
    }

    #[test]
    fn format_hashed_lines_numbers_from_offset() {
        let out = format_hashed_lines("alpha\nbeta", 10);
        assert!(out.output.contains("10|"));
        assert!(out.output.contains("11|"));
        assert!(!out.truncated);
    }
}
