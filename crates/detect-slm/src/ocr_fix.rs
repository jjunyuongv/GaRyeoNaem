//! OCR 오인식 보정 탐지 (OCR vs SLM 비교 C1, `run-images --slm-fix`)
//!
//! 저신뢰 OCR 줄 하나를 텍스트 SLM에 보내, OCR이 틀리게 읽은 개인정보(`2,740,00o`·`이0-856-072`·`179-Q5-93891`)를
//! **줄에 찍힌 글자 그대로** 짚게 한다. 위치는 SLM이 아니라 OCR 글자 박스에서 가져오므로, 답은 그 줄 안에서
//! 다시 찾는다 — 0개면 버림(환각), 여러 개면 모두 가림 (유출 방지 우선, 원문 재검색 규칙은 [`crate::find_all`]).
//! 고친 값은 받지 않는다 (예비 시험에서 속도 차이 없고, 가림에는 위치만 필요).

use std::time::Duration;

use pii_core::Label;
use serde_json::{Value, json};

use crate::SlmError;

const SYSTEM: &str = "너는 OCR(글자 인식)이 읽은 한국어·영어 근로계약서 한 줄에서 개인정보를 찾는 도구다. OCR은 글자를 틀리게 읽는다: 숫자 0을 o·O·Q·u로, 1을 l·I·t로, 쉼표를 마침표로, 하이픈을 ·로, 한글 받침·모음을 비슷한 글자로(예: 증→중, 례→레, 조→소).\n\
줄에서 개인정보로 보이는 부분을 찾아 각각 label과 span을 준다.\n\
- label: PHONE(개인 전화) / SALARY(급여·수당 금액) / BIRTH_DATE(생년월일) / BIZ_NO(개인사업자 등록번호) / ACCOUNT(계좌) / RRN(주민등록번호) / FRN(외국인등록번호) / PASSPORT(여권번호) / EMAIL / EMP_ID(사번) / NAME(사람 이름) / ADDRESS(주소) / HEALTH(질병·장애) / UNION(노동조합) / CRIMINAL(죄명) / RELIGION(종교) / POLITICAL(정당)\n\
- span: 줄에 **찍힌 그대로**의 글자 (틀린 글자도 고치지 말고 그대로 복사)\n\
회사 대표번호·법 조항·날짜 아닌 숫자·양식 문구는 뽑지 않는다. 없으면 빈 배열.";

const LABELS: [&str; 17] = [
    "PHONE",
    "SALARY",
    "BIRTH_DATE",
    "BIZ_NO",
    "ACCOUNT",
    "RRN",
    "FRN",
    "PASSPORT",
    "EMAIL",
    "EMP_ID",
    "NAME",
    "ADDRESS",
    "HEALTH",
    "UNION",
    "CRIMINAL",
    "RELIGION",
    "POLITICAL",
];

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "label": {"type": "string", "enum": LABELS},
                        "span": {"type": "string"}
                    },
                    "required": ["label", "span"]
                }
            }
        },
        "required": ["items"]
    })
}

/// 문자열 라벨 → [`Label`] (직렬화 이름 그대로)
pub fn parse_label(s: &str) -> Option<Label> {
    serde_json::from_value(Value::String(s.to_string())).ok()
}

/// 보정 탐지 대상 줄인가: 숫자처럼 보이는 글자(숫자·OCR이 숫자로 헷갈리는 o·O·Q·l·I·u)가 `min_digits`개 이상이고
/// 그중 진짜 숫자가 2개 이상, 또는 신뢰도가 아주 낮은(`< low_conf`) 한글 문장(6글자 이상)
pub fn is_candidate(
    text: &str,
    conf: f32,
    max_conf: f32,
    min_digits: usize,
    low_conf: f32,
) -> bool {
    if conf >= max_conf {
        return false;
    }
    let digits = text.chars().filter(char::is_ascii_digit).count();
    let digit_like = text
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, 'o' | 'O' | 'Q' | 'l' | 'I' | 'u'))
        .count();
    let hangul = text
        .chars()
        .filter(|c| ('\u{AC00}'..='\u{D7A3}').contains(c))
        .count();
    (digit_like >= min_digits && digits >= 2) || (conf < low_conf && hangul >= 6)
}

pub struct OcrFixClient {
    url: String,
    http: reqwest::blocking::Client,
}

impl OcrFixClient {
    pub fn new(base_url: &str) -> Result<Self, SlmError> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|e| SlmError::Http(e.to_string()))?;
        Ok(OcrFixClient {
            url: format!("{}/v1/chat/completions", base_url.trim_end_matches('/')),
            http,
        })
    }

    /// OCR 줄 → (라벨, 줄에 찍힌 그대로의 span) 목록. 줄 안에 있는지는 부르는 쪽에서 [`crate::find_all`]로 확인
    pub fn find(&self, line: &str) -> Result<Vec<(Label, String)>, SlmError> {
        let body = json!({
            "messages": [
                {"role": "system", "content": SYSTEM},
                {"role": "user", "content": format!("줄: {line}")}
            ],
            "temperature": 0,
            "max_tokens": 256,
            "cache_prompt": true,
            "chat_template_kwargs": {"enable_thinking": false},
            "response_format": {"type": "json_schema", "json_schema": {"name": "pii", "schema": schema()}}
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
        let v: Value = serde_json::from_str(content).map_err(|_| SlmError::Format)?;
        Ok(v["items"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        Some((
                            parse_label(x["label"].as_str()?)?,
                            x["span"].as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_parse() {
        for l in LABELS {
            assert!(parse_label(l).is_some(), "{l}");
        }
        assert_eq!(parse_label("BIZ_NO"), Some(Label::BizNo));
        assert_eq!(parse_label("XX"), None);
    }

    #[test]
    fn candidates() {
        // 숫자 오인식 줄
        assert!(is_candidate(
            "Monthly wages (2,740,00o)won",
            0.9,
            0.95,
            4,
            0.8
        ));
        // 신뢰도 높으면 제외
        assert!(!is_candidate(
            "Monthly wages (2,740,00o)won",
            0.97,
            0.95,
            4,
            0.8
        ));
        // 숫자 없는 짧은 줄
        assert!(!is_candidate("사용자인", 0.5, 0.95, 4, 0.8));
        // 신뢰도 아주 낮은 한글 문장
        assert!(is_candidate(
            "근로시가늙해산업 노동소합서울지부에서",
            0.78,
            0.95,
            4,
            0.8
        ));
        // o가 많아도 진짜 숫자가 없으면 영어 낱말일 뿐
        assert!(!is_candidate("Monthly Normal wool", 0.9, 0.95, 4, 0.8));
    }
}
