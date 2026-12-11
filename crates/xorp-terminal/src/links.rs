use std::ops::Range;

const SCHEMES: [&str; 2] = ["https://", "http://"];

fn is_delimiter(c: char) -> bool {
    c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '`')
}

fn scheme_len_at(chars: &[char], i: usize) -> Option<usize> {
    SCHEMES.iter().find_map(|s| {
        let n = s.chars().count();
        let end = i.checked_add(n)?;
        let slice = chars.get(i..end)?;
        slice
            .iter()
            .zip(s.chars())
            .all(|(a, b)| a.eq_ignore_ascii_case(&b))
            .then_some(n)
    })
}

fn closer_for(c: char) -> Option<char> {
    match c {
        ')' => Some('('),
        ']' => Some('['),
        '}' => Some('{'),
        _ => None,
    }
}

/// The `http(s)` URL covering char index `col` in `line`, as a char range plus
/// its text. Trailing sentence punctuation and unbalanced closing brackets are
/// excluded.
pub fn url_at(line: &str, col: usize) -> Option<(Range<usize>, String)> {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let starts_here = (i == 0 || !chars[i - 1].is_alphanumeric())
            .then(|| scheme_len_at(&chars, i))
            .flatten();
        let Some(scheme) = starts_here else {
            i += 1;
            continue;
        };
        let mut end = i;
        while end < chars.len() && !is_delimiter(chars[end]) {
            end += 1;
        }
        let raw_end = end;
        while end > i + scheme {
            let last = chars[end - 1];
            let strip = if let Some(open) = closer_for(last) {
                let count = |c| chars[i..end].iter().filter(|&&x| x == c).count();
                count(open) < count(last)
            } else {
                ".,;:!?'\"".contains(last)
            };
            if !strip {
                break;
            }
            end -= 1;
        }
        if end > i + scheme && (i..end).contains(&col) {
            return Some((i..end, chars[i..end].iter().collect()));
        }
        i = raw_end.max(i + 1);
    }
    None
}
