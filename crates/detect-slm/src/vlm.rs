//! VLM 직접 추출 (OCR vs SLM 비교 B, `run-images --vlm-direct`)
//!
//! OCR 없이 쪽 이미지 한 장을 범용 VLM(Qwen3.5-4B + mmproj)에 보내 개인정보마다 라벨과 상자(`bbox_2d`,
//! 0~1000 상대 좌표)를 받는다. 값 글자는 받지만 쓰지 않는다(로그에도 남기지 않음) — 가림은 상자로만.
//! 출력 형식은 Qwen 계열이 학습한 자유 JSON 배열(스키마 강제와 예비 시험 결과가 같았음)이고, 길어서 잘린
//! 응답은 마지막 완전한 항목까지 살린다.

use std::time::Duration;

use pii_core::Label;
use serde_json::{Value, json};

use crate::SlmError;
use crate::ocr_fix::parse_label;
use crate::vl::base64;

const PROMPT: &str = "이 근로계약서 이미지에서 개인정보를 모두 찾아라. 각 항목마다\n\
- label: NAME(사람 이름) / RRN(주민등록번호) / FRN(외국인등록번호) / PASSPORT / DRIVER_LICENSE / PHONE(개인 전화) / EMAIL / ADDRESS(개인 주소) / ACCOUNT(계좌번호) / BIRTH_DATE(생년월일) / SALARY(임금·수당 금액) / BIZ_NO(개인사업자 등록번호) / EMP_ID(사번) / HEALTH / UNION / CRIMINAL / RELIGION / POLITICAL / SIGNATURE(서명·도장)\n\
- text: 이미지에 적힌 값\n\
- bbox_2d: 그 값만 감싸는 상자 [x1, y1, x2, y2] (0~1000 상대 좌표)\n\
를 JSON 배열 [{\"label\":..., \"text\":..., \"bbox_2d\":[x1,y1,x2,y2]}, ...] 로만 답한다. 양식의 고정 문구·회사 대표번호·법 조항은 뽑지 않는다.";

/// VLM이 준 항목 하나 (값 글자는 버림)
#[derive(Debug, Clone, PartialEq)]
pub struct VlmItem {
    /// 모르는 라벨이면 None (유출 방지 우선: 부르는 쪽에서 그래도 가림)
    pub label: Option<Label>,
    /// 0~1000 상대 좌표 [x1, y1, x2, y2] (정렬됨)
    pub bbox: [f32; 4],
}

/// 응답 글에서 항목 배열을 꺼낸다 (```json 감싸기·잘린 끝 허용)
pub fn parse_items(content: &str) -> Vec<VlmItem> {
    let Some(start) = content.find('[') else {
        return Vec::new();
    };
    let body = &content[start..];
    let arr: Vec<Value> =
        match serde_json::from_str::<Vec<Value>>(body.rfind(']').map_or(body, |e| &body[..=e])) {
            Ok(a) => a,
            Err(_) => {
                // 잘린 응답: 마지막 '}'까지 자르고 ']'를 붙여 다시
                let Some(e) = body.rfind('}') else {
                    return Vec::new();
                };
                serde_json::from_str(&format!("{}]", &body[..=e])).unwrap_or_default()
            }
        };
    arr.iter()
        .filter_map(|x| {
            let b = x["bbox_2d"].as_array()?;
            if b.len() != 4 {
                return None;
            }
            let v: Vec<f32> = b
                .iter()
                .filter_map(|n| n.as_f64())
                .map(|n| n as f32)
                .collect();
            if v.len() != 4 {
                return None;
            }
            Some(VlmItem {
                label: x["label"].as_str().and_then(parse_label),
                bbox: [
                    v[0].min(v[2]),
                    v[1].min(v[3]),
                    v[0].max(v[2]),
                    v[1].max(v[3]),
                ],
            })
        })
        .collect()
}

pub struct VlmClient {
    url: String,
    http: reqwest::blocking::Client,
}

/// 호출 결과 (토큰 수는 시간 해석용)
#[derive(Debug, Clone, Default)]
pub struct VlmPage {
    pub items: Vec<VlmItem>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

impl VlmClient {
    pub fn new(base_url: &str) -> Result<Self, SlmError> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(900))
            .build()
            .map_err(|e| SlmError::Http(e.to_string()))?;
        Ok(VlmClient {
            url: format!("{}/v1/chat/completions", base_url.trim_end_matches('/')),
            http,
        })
    }

    /// 쪽 이미지(PNG 바이트) → 개인정보 상자들
    pub fn extract(&self, png: &[u8]) -> Result<VlmPage, SlmError> {
        let body = json!({
            "messages": [{"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{}", base64(png))}},
                {"type": "text", "text": PROMPT}
            ]}],
            "temperature": 0,
            "max_tokens": 2500,
            "chat_template_kwargs": {"enable_thinking": false}
        });
        let r: Value = self
            .http
            .post(&self.url)
            .json(&body)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json())
            .map_err(|e| SlmError::Http(e.to_string()))?;
        let content = r["choices"][0]["message"]["content"]
            .as_str()
            .ok_or(SlmError::Format)?;
        Ok(VlmPage {
            items: parse_items(content),
            prompt_tokens: r["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
            completion_tokens: r["usage"]["completion_tokens"].as_u64().unwrap_or(0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_and_truncated() {
        let a = "```json\n[{\"label\":\"PHONE\",\"text\":\"x\",\"bbox_2d\":[300,10,100,20]}]\n```";
        let v = parse_items(a);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].label, Some(Label::Phone));
        assert_eq!(v[0].bbox, [100.0, 10.0, 300.0, 20.0]);
        // 잘린 응답: 완전한 항목까지만
        let t = "[{\"label\":\"NAME\",\"text\":\"a\",\"bbox_2d\":[1,2,3,4]},{\"label\":\"ADD";
        let v = parse_items(t);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].label, Some(Label::Name));
        // 모르는 라벨·상자 모양 틀림
        let u = "[{\"label\":\"COMPANY\",\"bbox_2d\":[1,2,3,4]},{\"label\":\"NAME\",\"bbox_2d\":[1,2]}]";
        let v = parse_items(u);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].label, None);
        assert!(parse_items("없음").is_empty());
    }
}
