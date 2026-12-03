//! PaddleOCR-VL 줄 읽기 (ISSUE-010 시험, `run-images --vl`): llama-server(PaddleOCR-VL GGUF + mmproj)에
//! 잘라낸 줄 이미지(PNG) 한 장씩 공식 글자 인식 프롬프트 `OCR:`로 보내 글을 받는다. 글자 위치는 주지 않는다.
//! 결과는 탐지를 더하는 데만 쓴다 (원래 OCR 탐지는 지우지 않음 — 호출하는 쪽 원칙)

use std::time::Duration;

use serde_json::{Value, json};

use crate::SlmError;

/// PaddleOCR-VL 공식 글자 인식 프롬프트
const PROMPT: &str = "OCR:";

/// 범용 VLM(Qwen3.5 + mmproj)용 줄 읽기 프롬프트 (OCR vs SLM 비교 C2, `--vl-prompt qwen`)
pub const QWEN_LINE_PROMPT: &str = "이 이미지는 문서에서 잘라낸 한 줄이다. 적힌 글자를 그대로 옮겨 적어라. 설명·따옴표 없이 글자만 출력한다.";

pub struct VlClient {
    url: String,
    http: reqwest::blocking::Client,
    /// None이면 PaddleOCR-VL 공식 프롬프트 `OCR:`
    prompt: Option<String>,
}

/// 표준 base64 (패딩 포함)
pub(crate) fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(c.get(1).copied().unwrap_or(0)) << 8)
            | u32::from(c.get(2).copied().unwrap_or(0));
        let idx = [(n >> 18) & 63, (n >> 12) & 63, (n >> 6) & 63, n & 63];
        for (i, k) in idx.iter().enumerate() {
            if i <= c.len() {
                out.push(char::from(T[*k as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

impl VlClient {
    pub fn new(base_url: &str) -> Result<Self, SlmError> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| SlmError::Http(e.to_string()))?;
        Ok(VlClient {
            url: format!("{}/v1/chat/completions", base_url.trim_end_matches('/')),
            http,
            prompt: None,
        })
    }

    /// 범용 VLM용: 프롬프트를 바꾸고 생각 모드를 끈다
    pub fn with_prompt(mut self, prompt: &str) -> Self {
        self.prompt = Some(prompt.to_string());
        self
    }

    /// 줄 이미지(PNG 바이트) → 읽은 글 (temperature 0)
    pub fn read(&self, png: &[u8]) -> Result<String, SlmError> {
        let mut body = json!({
            "messages": [{"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{}", base64(png))}},
                {"type": "text", "text": self.prompt.as_deref().unwrap_or(PROMPT)}
            ]}],
            "temperature": 0,
            "max_tokens": 256
        });
        if self.prompt.is_some() {
            body["chat_template_kwargs"] = json!({"enable_thinking": false});
        }
        let r: Value = self
            .http
            .post(&self.url)
            .json(&body)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json())
            .map_err(|e| SlmError::Http(e.to_string()))?;
        r["choices"][0]["message"]["content"]
            .as_str()
            .map(str::to_string)
            .ok_or(SlmError::Format)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (i, o) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }
}
