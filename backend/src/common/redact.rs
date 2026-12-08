//! 日志脱敏：会话令牌与 Cookie 值不得原样写入日志或错误上下文。

use std::sync::LazyLock;

/// 敏感键（JSON 字段名 / Cookie 名 / query 参数名），匹配时忽略大小写。
const SENSITIVE_KEYS: &[&str] = &[
    "bduss",
    "stoken",
    "ptoken",
    "panpsc",
    "csrftoken",
    "baiduid",
    "passid",
    "sboxtkn",
    "bdstoken",
    "randsk",
    "safesign",
    "safetpl",
    "saferand",
];

/// JSON 形式：`"bdstoken":"xxx"`。
static JSON_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(&format!(
        r#"(?i)("(?:{})"\s*:\s*)"[^"]*""#,
        SENSITIVE_KEYS.join("|")
    ))
    .expect("脱敏正则字面量不会编译失败")
});

/// 键值形式：`BDUSS=xxx`（Cookie 头、query 参数、Set-Cookie）。
static KV_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(&format!(
        r#"(?i)\b((?:{})=)[^;&\s"']*"#,
        SENSITIVE_KEYS.join("|")
    ))
    .expect("脱敏正则字面量不会编译失败")
});

/// 脱敏文本中的会话令牌与 Cookie 值。
///
/// 使用规约：所有可能含令牌/Cookie 的原始响应体、请求头与 Set-Cookie 在进入
/// `info!` / `debug!` / `warn!` / `error!` 或 `anyhow` 上下文之前必须先经过本函数。
pub fn redact_secrets(text: &str) -> String {
    let masked = JSON_RE.replace_all(text, r#"${1}"<redacted>""#);
    KV_RE.replace_all(&masked, "${1}<redacted>").to_string()
}

#[cfg(test)]
mod tests {
    use super::redact_secrets;

    #[test]
    fn masks_json_token_fields() {
        let body = r#"{"errno":132,"authwidget":{"saferand":"r1","safesign":"sig123","safetpl":"tplA"},"login_info":{"bdstoken":"abc123"}}"#;
        let red = redact_secrets(body);
        assert!(red.contains(r#""saferand":"<redacted>""#));
        assert!(red.contains(r#""safesign":"<redacted>""#));
        assert!(red.contains(r#""safetpl":"<redacted>""#));
        assert!(red.contains(r#""bdstoken":"<redacted>""#));
        assert!(!red.contains("sig123"));
        assert!(!red.contains("abc123"));
    }

    #[test]
    fn masks_cookie_and_query_pairs() {
        let header = "BDUSS=abc; Domain=.baidu.com; csrfToken=xyz; PANPSC=123%3A456";
        let red = redact_secrets(header);
        assert_eq!(
            red,
            "BDUSS=<redacted>; Domain=.baidu.com; csrfToken=<redacted>; PANPSC=<redacted>"
        );

        let url = "https://pan.baidu.com/api/create?bdstoken=tok&clienttype=0&randsk=sk";
        assert_eq!(
            redact_secrets(url),
            "https://pan.baidu.com/api/create?bdstoken=<redacted>&clienttype=0&randsk=<redacted>"
        );
    }

    #[test]
    fn leaves_plain_body_untouched() {
        let body = r#"{"errno":0,"taskid":1,"list":[{"server_filename":"a.txt"}]}"#;
        assert_eq!(redact_secrets(body), body);
    }
}
