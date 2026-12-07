//! 预览用的文本节选。
//!
//! 文本框排版一整行很长的文本（压缩过的 js / json，动辄几十 KB 一行）会卡死界面，
//! 所以预览只显示开头一段，超长的行按固定字数分段。复制、导出仍用完整原文。

/// 预览最多显示的字节数。
pub const MAX_BYTES: usize = 32 * 1024;
/// 单行超过这么多字符就分段显示。
pub const LINE_CHARS: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excerpt {
    pub text: String,
    /// 只显示了开头 `max_bytes` 字节。
    pub truncated: bool,
    /// 有超长的行被分段显示。
    pub folded: bool,
}

/// 取 `text` 开头至多 `max_bytes` 字节（不截断多字节字符），
/// 超过 `line_chars` 个字符的行每隔 `line_chars` 个字符插一个换行。
pub fn excerpt(text: &str, max_bytes: usize, line_chars: usize) -> Excerpt {
    let line_chars = line_chars.max(1);
    let mut out = String::with_capacity(text.len().min(max_bytes) + 64);
    let mut used = 0;
    let mut col = 0;
    let mut folded = false;
    for c in text.chars() {
        if used + c.len_utf8() > max_bytes {
            return Excerpt {
                text: out,
                truncated: true,
                folded,
            };
        }
        used += c.len_utf8();
        if c == '\n' {
            col = 0;
        } else {
            if col == line_chars {
                out.push('\n');
                col = 0;
                folded = true;
            }
            col += 1;
        }
        out.push(c);
    }
    Excerpt {
        text: out,
        truncated: false,
        folded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_unchanged() {
        let e = excerpt("a\nbc\n", 100, 10);
        assert_eq!(e.text, "a\nbc\n");
        assert!(!e.truncated && !e.folded);
    }

    #[test]
    fn long_line_is_folded_every_n_chars() {
        let e = excerpt("abcdefg\nxy", 100, 3);
        assert_eq!(e.text, "abc\ndef\ng\nxy");
        assert!(e.folded && !e.truncated);
    }

    #[test]
    fn line_of_exactly_n_chars_is_not_folded() {
        let e = excerpt("abc\nabc", 100, 3);
        assert_eq!(e.text, "abc\nabc");
        assert!(!e.folded);
    }

    #[test]
    fn truncates_on_char_boundary() {
        // 「汉」3 字节：限 7 字节只能放下两个。
        let e = excerpt("汉汉汉", 7, 100);
        assert_eq!(e.text, "汉汉");
        assert!(e.truncated);
    }

    #[test]
    fn large_single_line_stays_within_limits() {
        let line = "x".repeat(100_000);
        let e = excerpt(&line, MAX_BYTES, LINE_CHARS);
        assert!(e.truncated && e.folded);
        let longest = e.text.lines().map(str::len).max().unwrap();
        assert_eq!(longest, LINE_CHARS);
        assert!(e.text.replace('\n', "").len() == MAX_BYTES);
    }
}
