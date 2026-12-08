//! 粘贴板：把一段文本存到固定的 iobs key 上，多台机器 / 多个环境之间互相复制粘贴。
//!
//! 设计要点：
//! - key 固定（默认 `czfscopybord001`，可用配置 `clipboard_key` 覆盖），内容就是**一段纯文本**，
//!   覆盖式写入，不保留历史 —— 所以现有的 `download` / `url` 子命令不用改就能直接看内容。
//! - 走小文件直传，不分片；单份内容上限 [`MAX_BYTES`]，超限直接报错。
//! - 服务端文件名固定带 `.png`：bucket 会拒绝部分后缀（实测 `.bin` 返回 402），
//!   历史文件用的就是这招。
//! - **空内容不能直接写**：`upload_small_bytes` 对 0 字节请求体会跳过请求，
//!   写空等于什么都没发生。所以「清空」写入一个换行作为空标记，读回时把纯空白当作空。
//! - 日志与报错只带长度和预览，绝不打印全文（粘贴板里很可能有机密）。

use crate::error::{fail, AppError, Res};
use crate::iobs::Iobs;
use crate::progress::{human_bytes, Progress};

/// 粘贴板默认 iobs key
pub const DEFAULT_KEY: &str = "czfscopybord001";

/// 单份内容上限：1MB（走小文件直传，超过 10MB 才会触发分片，这里没必要）
pub const MAX_BYTES: usize = 1024 * 1024;

/// 「空」的哨兵内容：纯空白，读回时会被 [`decode`] 归一成空串
const EMPTY_MARK: &str = "\n";

/// 服务端保存用的文件名（bucket 后缀白名单限制，统一用 .png）
pub fn file_name(key: &str) -> String {
    format!("{}.png", key)
}

/// 写入前归一 + 校验：纯空白按空标记处理，超限报错
pub fn encode(text: &str) -> Res<Vec<u8>> {
    let body = if text.trim().is_empty() { EMPTY_MARK } else { text };
    let bytes = body.as_bytes();
    if bytes.len() > MAX_BYTES {
        return fail(
            2,
            format!(
                "粘贴板内容过大：{}，上限 {}（粘贴板只走小文件直传）",
                human_bytes(bytes.len() as u64),
                human_bytes(MAX_BYTES as u64)
            ),
        );
    }
    Ok(bytes.to_vec())
}

/// 读回后归一：纯空白视为空；非法 UTF-8 用 lossy 兜底，不让界面崩
pub fn decode(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes).to_string();
    if s.trim().is_empty() {
        String::new()
    } else {
        s
    }
}

/// key 还不存在（服务端 404）时按「空粘贴板」处理，不当成错误
pub fn is_missing(e: &AppError) -> bool {
    e.msg.contains("404")
}

/// 覆盖写入粘贴板
pub fn save(io: &Iobs, key: &str, text: &str) -> Res<()> {
    let data = encode(text)?;
    let mut prog = Progress::new("clipboard", 0, false);
    io.upload_small_bytes(key, &file_name(key), &data, &mut prog)?;
    io.client.note(
        "OK",
        format!("粘贴板已写入：key={} 大小={}", key, human_bytes(data.len() as u64)),
    );
    Ok(())
}

/// 读取粘贴板最新内容（每次都是一次真实请求，没有本地缓存）
pub fn load(io: &Iobs, key: &str) -> Res<String> {
    match io.download_bytes(key) {
        Ok(buf) => {
            let text = decode(&buf);
            io.client.note(
                "OK",
                format!("粘贴板已读取：key={} 大小={}", key, human_bytes(buf.len() as u64)),
            );
            Ok(text)
        }
        Err(e) if is_missing(&e) => {
            io.client.note("INFO", format!("粘贴板为空（key={} 尚不存在）", key));
            Ok(String::new())
        }
        Err(e) => Err(e),
    }
}

/// 清空粘贴板（写入空标记）
pub fn clear(io: &Iobs, key: &str) -> Res<()> {
    save(io, key, "")
}

/// 日志/提示用的预览：只取首行前 N 个字符，避免把全文打到日志里
pub fn preview(text: &str, max_chars: usize) -> String {
    let first = text.lines().next().unwrap_or("");
    let mut out: String = first.chars().take(max_chars).collect();
    if first.chars().count() > max_chars || text.lines().count() > 1 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_name_uses_png() {
        assert_eq!(file_name(DEFAULT_KEY), "czfscopybord001.png");
    }

    #[test]
    fn encode_keeps_text() {
        assert_eq!(encode("hello 世界").unwrap(), "hello 世界".as_bytes().to_vec());
    }

    #[test]
    fn encode_empty_becomes_marker() {
        // 0 字节会被 upload_small_bytes 跳过，所以空必须落成非空标记
        assert_eq!(encode("").unwrap(), b"\n".to_vec());
        assert_eq!(encode("   \n\t ").unwrap(), b"\n".to_vec());
    }

    #[test]
    fn encode_rejects_oversize() {
        let big = "a".repeat(MAX_BYTES + 1);
        let err = encode(&big).err().expect("超限应当报错");
        assert_eq!(err.code, 2);
        assert!(err.msg.contains("过大"));
    }

    #[test]
    fn encode_accepts_exact_limit() {
        let ok = "a".repeat(MAX_BYTES);
        assert_eq!(encode(&ok).unwrap().len(), MAX_BYTES);
    }

    #[test]
    fn decode_normalizes_blank() {
        assert_eq!(decode(b"\n"), "");
        assert_eq!(decode(b"  \r\n\t"), "");
        assert_eq!(decode(b""), "");
        assert_eq!(decode(b"abc"), "abc");
    }

    #[test]
    fn decode_is_lossy_on_bad_utf8() {
        assert_eq!(decode(&[0x61, 0xff, 0x62]), "a\u{FFFD}b");
    }

    #[test]
    fn round_trip() {
        let text = "第一行\n第二行\n";
        assert_eq!(decode(&encode(text).unwrap()), text);
        assert_eq!(decode(&encode("").unwrap()), "");
    }

    #[test]
    fn preview_truncates() {
        assert_eq!(preview("abc", 10), "abc");
        assert_eq!(preview("abcdef", 3), "abc…");
        assert_eq!(preview("a\nb", 10), "a…");
        assert_eq!(preview("", 10), "");
    }

    #[test]
    fn missing_detection() {
        assert!(is_missing(&AppError::new(4, "下载失败：HTTP 404 Not Found")));
        assert!(!is_missing(&AppError::new(3, "网络错误: timeout")));
    }
}
