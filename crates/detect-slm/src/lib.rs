//! SLM 민감정보 탐지 (PLAN.md 11단계, 실험 E4) — `llama-server`(OpenAI 호환 API)
//!
//! - **트리거 방식**: 규칙 팩의 SLM 트리거 단어가 있는 줄(청크)만 보낸다
//! - JSON 스키마로 출력 강제 → `{"items": [{"label": "HEALTH", "text": "…"}]}`
//! - **원문 재검색**: SLM이 준 문자열은 그 청크 안에서만 찾는다. 0개면 버림(환각), 여러 개면 모두 가림.
//!   정확히 안 맞으면 공백을 무시하고 한 번 더 찾는다
//! - 시스템 프롬프트(라벨 정의 + 예시)는 매 요청 같아서 llama-server 프롬프트 캐시에 남는다 (실서비스 조건)
//! - few-shot 예시는 합성 문장 풀에 없는 값으로만 만든다 (평가 부풀림 방지)

pub mod ocr_fix;
pub mod vl;
pub mod vlm;

/// llama-server가 떠 있고 모델을 다 올렸는가 (`GET /health` = 200, 2초 안에)
pub fn server_ready(base_url: &str) -> bool {
    let Ok(http) = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
    else {
        return false;
    };
    http.get(format!("{}/health", base_url.trim_end_matches('/')))
        .send()
        .is_ok_and(|r| r.status().is_success())
}

use std::time::{Duration, Instant};

use pii_core::{CharOffset, Detection, Detector, Label};
use serde_json::{Value, json};

#[derive(Debug, thiserror::Error)]
pub enum SlmError {
    #[error("SLM 서버 요청 실패: {0}")]
    Http(String),
    #[error("SLM 응답 형식 오류")]
    Format,
}

const SYSTEM: &str = "너는 한국어 근로계약서 문장에서 민감정보를 찾는 도구다. 아래 다섯 가지에 해당하는 표현을 문장에 나온 그대로(글자 하나도 바꾸지 말고) 뽑는다. 민감정보를 드러내는 명사구 전체를 뽑는다: 병명 뒤에 붙은 경과 표현(예: 수술 후 회복), 조합 이름 뒤의 지부·지회·분과까지 포함한다.\n\
- HEALTH: 질병·장애·임신 등 건강 상태 (예: 병명, 장애 종류, 임신 주수)\n\
- UNION: 노동조합 이름 또는 노동조합 가입·활동 사실을 드러내는 조합 이름\n\
- CRIMINAL: 범죄·전과의 죄명\n\
- RELIGION: 종교 이름\n\
- POLITICAL: 정당·정치단체 이름\n\
해당하는 것이 없으면 빈 배열을 준다. 회사명·날짜·금액·법 조항은 뽑지 않는다.\n\
\n\
예시 1) 문장: 근로자는 편두통 치료를 위해 월 1회 반차를 사용할 수 있다.\n\
답: {\"items\":[{\"label\":\"HEALTH\",\"text\":\"편두통\"}]}\n\
예시 2) 문장: 근로자가 무릎 인대 수술 후 재활로 통원하는 날은 유급으로 한다.\n\
답: {\"items\":[{\"label\":\"HEALTH\",\"text\":\"무릎 인대 수술 후 재활\"}]}\n\
예시 3) 문장: 근로자가 푸른바다노동조합 부산지부 조합원으로서 활동하는 것을 이유로 불이익을 주지 않는다.\n\
답: {\"items\":[{\"label\":\"UNION\",\"text\":\"푸른바다노동조합 부산지부\"}]}\n\
예시 4) 문장: 근로자는 공무집행방해 전과가 있음을 회사에 알렸다.\n\
답: {\"items\":[{\"label\":\"CRIMINAL\",\"text\":\"공무집행방해\"}]}\n\
예시 5) 문장: 회사는 근로자가 성공회 신자로서 주일 예배에 참석하는 것을 보장한다.\n\
답: {\"items\":[{\"label\":\"RELIGION\",\"text\":\"성공회\"}]}\n\
예시 6) 문장: 근로자의 들꽃당 당원 활동은 근무시간 외에만 한다.\n\
답: {\"items\":[{\"label\":\"POLITICAL\",\"text\":\"들꽃당\"}]}\n\
예시 7) 문장: 연장근로에 대하여는 근로기준법 제56조에 따라 가산하여 지급한다.\n\
답: {\"items\":[]}";

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "label": {"type": "string", "enum": ["HEALTH", "UNION", "CRIMINAL", "RELIGION", "POLITICAL"]},
                        "text": {"type": "string"}
                    },
                    "required": ["label", "text"]
                }
            }
        },
        "required": ["items"]
    })
}

/// SLM 호출 통계 (값은 담지 않음)
#[derive(Debug, Clone, Default)]
pub struct SlmStats {
    pub chunks: usize,
    pub triggered: usize,
    pub calls: usize,
    pub items: usize,
    /// 원문에서 못 찾아 버린 항목 (환각)
    pub dropped: usize,
    /// 청크 안에서 여러 번 나와 모두 가린 항목
    pub multi: usize,
    pub seconds: f64,
}

pub struct SlmClient {
    url: String,
    http: reqwest::blocking::Client,
    triggers: Vec<String>,
    generic: Vec<String>,
    /// 트리거가 이 낱말 안에서 걸린 것은 세지 않음 (팩 `[slm] trigger_exclude`)
    trigger_exclude: Vec<String>,
    /// Some(제목 단어)면 그 제목 줄 다음부터 날짜 줄 전까지는 트리거 없이도 모두 보냄 (E4b: 특약 전체)
    section: Option<String>,
    /// 구역을 여는 조·항목 제목 (팩 `[slm] section_titles`, 예: "기타") — `section`이 켜져 있을 때만 쓴다
    section_titles: Vec<String>,
    /// 구역 제목 단어가 이 낱말 안에서 걸린 줄은 구역을 열지 않음 (팩 `[slm] section_exclude`, 예: "특약서")
    section_exclude: Vec<String>,
}

/// `word`가 `exclude` 낱말 밖에서 한 번이라도 나오는가 (부분 문자열).
/// 위치는 이 함수 안에서만 쓰는 바이트 위치다 (라벨 오프셋과 섞이지 않음)
fn occurs_outside(line: &str, word: &str, exclude: &[String]) -> bool {
    if word.is_empty() {
        return false;
    }
    let covered: Vec<(usize, usize)> = exclude
        .iter()
        .filter(|x| !x.is_empty())
        .flat_map(|x| {
            line.match_indices(x.as_str())
                .map(|(i, m)| (i, i + m.len()))
        })
        .collect();
    line.match_indices(word)
        .any(|(i, m)| !covered.iter().any(|c| c.0 <= i && i + m.len() <= c.1))
}

const OPEN_BRACKETS: [char; 6] = ['(', '[', '【', '〔', '<', '「'];
const CLOSE_BRACKETS: [char; 6] = [')', ']', '】', '〕', '>', '」'];

/// 줄 머리의 번호 모양
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Numbering {
    /// `제10조`, `제10조의2`
    Article,
    /// `11.`, `11)`
    Item,
    None,
}

/// 공백을 뺀 줄에서 머리 번호를 떼고 (번호 모양, 나머지 시작 위치)를 준다
fn strip_numbering(s: &[char]) -> (Numbering, usize) {
    let digits = |from: usize| {
        s[from.min(s.len())..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count()
    };
    if s.first() == Some(&'제') {
        let n = digits(1);
        if n > 0 && s.get(1 + n) == Some(&'조') {
            let mut end = 2 + n;
            if s.get(end) == Some(&'의') && digits(end + 1) > 0 {
                end += 1 + digits(end + 1);
            }
            return (Numbering::Article, end);
        }
    }
    let n = digits(0);
    if (1..=2).contains(&n) && matches!(s.get(n), Some('.' | ')')) {
        return (Numbering::Item, n + 1);
    }
    (Numbering::None, 0)
}

/// 이 줄이 `titles` 중 하나를 제목으로 하는 조·항목 머리인가 (공백 무시).
/// 맞는 꼴: `11. 기 타`, `기타사항`, `제10조(기타)`, `제10조 【기타】 본문…`. 아닌 꼴: `- 기타급여(제수당 등) : …`
pub fn is_section_title(line: &str, titles: &[String]) -> bool {
    let s: Vec<char> = line.chars().filter(|c| !c.is_whitespace()).collect();
    let (_, at) = strip_numbering(&s);
    let rest = &s[at..];
    let name: Vec<char> = match rest.first() {
        // 괄호 제목: 닫는 괄호까지가 제목 (뒤에 본문이 이어져도 됨)
        Some(c) if OPEN_BRACKETS.contains(c) => rest[1..]
            .iter()
            .take_while(|c| !CLOSE_BRACKETS.contains(c))
            .copied()
            .collect(),
        // 괄호 없는 제목: 줄 전체가 제목 (끝의 쌍점은 뗌)
        _ => {
            let n = rest
                .iter()
                .rposition(|c| !matches!(c, ':' | '：'))
                .map_or(0, |i| i + 1);
            rest[..n].to_vec()
        }
    };
    !name.is_empty()
        && titles
            .iter()
            .any(|t| t.chars().eq(name.iter().copied()) && !t.is_empty())
}

/// 조 제목 줄인가: `제N조` 뒤에 괄호 제목이 오거나 아무것도 없는 줄 ("제6조에 따라 …" 같은 문장은 아님)
fn is_article_heading(line: &str) -> bool {
    let s: Vec<char> = line.chars().filter(|c| !c.is_whitespace()).collect();
    let (kind, at) = strip_numbering(&s);
    kind == Numbering::Article && s.get(at).is_none_or(|c| OPEN_BRACKETS.contains(c))
}

/// 열려 있는 구역
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Closed,
    /// 제목 단어(예: "특약")로 열림 — 날짜 줄·서명란에서만 닫는다
    Word,
    /// 조·항목 제목(예: "기타")으로 열림 — 다음 조 제목 줄에서도 닫는다
    Title,
}

/// SLM에 보낼 줄을 고른다: 트리거 줄 + (구역이 켜져 있으면) 구역 안의 8자 이상 줄.
/// 문서의 줄을 위에서부터 차례로 [`LineSelector::select`]에 넣는다 (구역 상태를 들고 있음)
pub struct LineSelector<'a> {
    triggers: &'a [String],
    exclude: &'a [String],
    section: Option<&'a str>,
    titles: &'a [String],
    section_exclude: &'a [String],
    state: Section,
}

impl<'a> LineSelector<'a> {
    pub fn new(
        triggers: &'a [String],
        exclude: &'a [String],
        section: Option<&'a str>,
        titles: &'a [String],
    ) -> Self {
        LineSelector {
            triggers,
            exclude,
            section,
            titles,
            section_exclude: &[],
            state: Section::Closed,
        }
    }

    /// 구역 제목 단어가 이 낱말 안에서만 걸린 줄은 구역을 열지 않는다 (예: 문서 제목 "근무조건계약특약서")
    pub fn with_section_exclude(mut self, exclude: &'a [String]) -> Self {
        self.section_exclude = exclude;
        self
    }

    /// 지금 구역이 열려 있는가
    pub fn in_section(&self) -> bool {
        self.state != Section::Closed
    }

    /// 이 줄을 SLM에 보낼 것인가. (보냄, 구역 줄이라서 보냄)
    pub fn select_why(&mut self, line: &str) -> (bool, bool) {
        let t = line.trim();
        let n = t.chars().count();
        // 구역 끝: 날짜 줄 (예: 2025년 5월 28일) 또는 서명란
        let is_date = n < 24 && t.contains('년') && t.contains('월') && t.contains('일');
        if self.state != Section::Closed && (is_date || t.contains("(서명") || t.contains("(인)"))
        {
            self.state = Section::Closed;
        }
        let mut section_line = self.state != Section::Closed && n >= 8;
        if let Some(h) = self.section {
            if n < 30 && occurs_outside(t, h, self.section_exclude) {
                self.state = Section::Word;
            } else if is_section_title(t, self.titles) {
                if self.state != Section::Word {
                    self.state = Section::Title;
                }
                // 제목과 본문이 한 줄인 조 ("제10조(기타) 이 계약에 …")는 그 줄도 구역 줄
                section_line = n >= 30;
            } else if self.state == Section::Title && is_article_heading(t) {
                self.state = Section::Closed;
                section_line = false;
            }
        }
        let triggered = is_triggered(line, self.triggers, self.exclude);
        (section_line || triggered, section_line)
    }

    pub fn select(&mut self, line: &str) -> bool {
        self.select_why(line).0
    }
}

/// 이 줄에 트리거 단어가 있는가 (부분 문자열). 제외 낱말 안에서만 걸린 트리거는 세지 않는다 —
/// 예: 트리거 `쟁의`·제외 `분쟁의`면 "분쟁의 해결"은 아니고 "노동쟁의"·"분쟁의 원인인 쟁의행위"는 맞다.
/// 위치는 이 함수 안에서만 쓰는 바이트 위치다 (라벨 오프셋과 섞이지 않음)
pub fn is_triggered(line: &str, triggers: &[String], exclude: &[String]) -> bool {
    let covered: Vec<(usize, usize)> = exclude
        .iter()
        .filter(|x| !x.is_empty())
        .flat_map(|x| {
            line.match_indices(x.as_str())
                .map(|(i, m)| (i, i + m.len()))
        })
        .collect();
    triggers.iter().filter(|t| !t.is_empty()).any(|t| {
        line.match_indices(t.as_str())
            .any(|(i, m)| !covered.iter().any(|c| c.0 <= i && i + m.len() <= c.1))
    })
}

fn label_of(s: &str) -> Option<Label> {
    Some(match s {
        "HEALTH" => Label::Health,
        "UNION" => Label::Union,
        "CRIMINAL" => Label::Criminal,
        "RELIGION" => Label::Religion,
        "POLITICAL" => Label::Political,
        _ => return None,
    })
}

/// 청크 안에서 값의 모든 위치 (정확히 → 없으면 공백 무시)
pub fn find_all(chunk: &[char], value: &str) -> Vec<(usize, usize)> {
    let v: Vec<char> = value.chars().collect();
    let mut out = Vec::new();
    if v.is_empty() {
        return out;
    }
    let mut i = 0;
    while i + v.len() <= chunk.len() {
        if chunk[i..i + v.len()] == v[..] {
            out.push((i, i + v.len()));
            i += v.len();
        } else {
            i += 1;
        }
    }
    if !out.is_empty() {
        return out;
    }
    // 공백 무시 비교
    let vs: Vec<char> = v.iter().copied().filter(|c| !c.is_whitespace()).collect();
    if vs.is_empty() {
        return out;
    }
    let idx: Vec<usize> = (0..chunk.len())
        .filter(|&k| !chunk[k].is_whitespace())
        .collect();
    let flat: Vec<char> = idx.iter().map(|&k| chunk[k]).collect();
    let mut i = 0;
    while i + vs.len() <= flat.len() {
        if flat[i..i + vs.len()] == vs[..] {
            out.push((idx[i], idx[i + vs.len() - 1] + 1));
            i += vs.len();
        } else {
            i += 1;
        }
    }
    out
}

impl SlmClient {
    pub fn new(
        base_url: &str,
        triggers: Vec<String>,
        generic: Vec<String>,
    ) -> Result<Self, SlmError> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|e| SlmError::Http(e.to_string()))?;
        Ok(SlmClient {
            url: format!("{}/v1/chat/completions", base_url.trim_end_matches('/')),
            http,
            triggers,
            generic,
            trigger_exclude: Vec::new(),
            section: None,
            section_titles: Vec::new(),
            section_exclude: Vec::new(),
        })
    }

    /// 구역 제목 단어 제외 낱말 (팩 `[slm] section_exclude`) — [`SlmClient::with_section`]을 켠 구성에서만 쓰인다
    pub fn with_section_exclude(mut self, exclude: Vec<String>) -> Self {
        self.section_exclude = exclude;
        self
    }

    /// 구역을 여는 조·항목 제목 (팩 `[slm] section_titles`) — [`SlmClient::with_section`]을 켠 구성에서만 쓰인다
    pub fn with_section_titles(mut self, titles: Vec<String>) -> Self {
        self.section_titles = titles;
        self
    }

    /// 트리거 제외 낱말 (팩 `[slm] trigger_exclude`) — 이 낱말 안에서 걸린 트리거로는 SLM에 보내지 않는다
    pub fn with_trigger_exclude(mut self, exclude: Vec<String>) -> Self {
        self.trigger_exclude = exclude;
        self
    }

    fn ask(&self, chunk: &str) -> Result<Vec<(String, String)>, SlmError> {
        let body = json!({
            "messages": [
                {"role": "system", "content": SYSTEM},
                {"role": "user", "content": format!("문장: {chunk}")}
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
                            x["label"].as_str()?.to_string(),
                            x["text"].as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// E4b: `heading`(예: "특약") 제목 줄 다음 줄들은 트리거 없이도 SLM에 보낸다
    pub fn with_section(mut self, heading: &str) -> Self {
        self.section = Some(heading.to_string());
        self
    }

    /// 문서 텍스트 → 민감정보 탐지 (트리거 단어가 있는 줄만 SLM에 보냄)
    pub fn detect(&self, text: &str) -> Result<(Vec<Detection>, SlmStats), SlmError> {
        let t0 = Instant::now();
        let mut stats = SlmStats::default();
        let mut out = Vec::new();
        let mut pos = 0usize;
        let mut selector = LineSelector::new(
            &self.triggers,
            &self.trigger_exclude,
            self.section.as_deref(),
            &self.section_titles,
        )
        .with_section_exclude(&self.section_exclude);
        for line in text.split_inclusive('\n') {
            let n = line.chars().count();
            stats.chunks += 1;
            if selector.select(line) {
                stats.triggered += 1;
                stats.calls += 1;
                let items = self.ask(line.trim_end())?;
                let chars: Vec<char> = line.chars().collect();
                for (label, value) in items {
                    stats.items += 1;
                    let Some(label) = label_of(&label) else {
                        continue;
                    };
                    if self.generic.iter().any(|g| g == value.trim()) {
                        stats.dropped += 1;
                        continue;
                    }
                    let hits = find_all(&chars, &value);
                    match hits.len() {
                        0 => stats.dropped += 1,
                        1 => {}
                        _ => stats.multi += 1,
                    }
                    for (s, e) in hits {
                        out.push(Detection {
                            label,
                            start: CharOffset(pos + s),
                            end: CharOffset(pos + e),
                            detector: Detector::Slm,
                        });
                    }
                }
            }
            pos += n;
        }
        stats.seconds = t0.elapsed().as_secs_f64();
        Ok((out, stats))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn research_rules() {
        let c: Vec<char> = "고혈압 치료와 고혈압 관리".chars().collect();
        assert_eq!(find_all(&c, "고혈압").len(), 2);
        // 공백 차이
        let c: Vec<char> = "허리 디스크 치료".chars().collect();
        assert_eq!(find_all(&c, "허리디스크"), vec![(0, 6)]);
        // 환각
        assert!(find_all(&c, "당뇨병").is_empty());
    }

    #[test]
    fn section_title_opens_and_next_article_closes() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        let titles = s(&["기타", "기타사항"]);
        for yes in [
            "11. 기 타",
            "12. 기타",
            "기타사항",
            "제10조(기타)",
            "제 10 조 【기타사항】",
            "제10조의2 (기타) 이 계약에 정하지 않은 사항은 관계 법령에 따른다.",
            "[기타]",
            "기타 :",
        ] {
            assert!(is_section_title(yes, &titles), "{yes}");
        }
        for no in [
            "- 기타급여(제수당 등) : 있음 ( ), 없음 ( )",
            "- 기타 제수당(시간외․야간․휴일근로수당 등): 580,000원",
            "8. 기타 근로조건",
            "제10조(손해배상)",
            "기타 필요한 사항은 따로 정한다.",
            "",
        ] {
            assert!(!is_section_title(no, &titles), "{no}");
        }
        assert!(is_article_heading("제11조(관할법원)"));
        assert!(is_article_heading("제 11 조 【관할】 소송은 …"));
        assert!(!is_article_heading(
            "제6조에 따라 최저임금액 이상을 지급한다."
        ));
        assert!(!is_article_heading("11. 기 타"));

        let none: Vec<String> = Vec::new();
        let pick = |section: Option<&str>, titles: &[String], lines: &[&str]| -> Vec<bool> {
            let mut sel = LineSelector::new(&none, &none, section, titles);
            lines.iter().map(|l| sel.select(l)).collect()
        };
        let doc = [
            "제10조(기타)",
            "근로자는 매주 수요일 오후 병원에 다녀온다는 점을 회사에 알렸다.",
            "짧은 줄",
            "제11조(관할법원)",
            "이 계약에 관한 소송은 회사 소재지 법원으로 한다.",
        ];
        // 제목으로 연 구역: 8자 이상 줄만, 다음 조 제목에서 닫힘
        assert_eq!(
            pick(Some("특약"), &titles, &doc),
            [false, true, false, false, false]
        );
        // 구역 구성이 꺼져 있거나 제목 목록이 비면 아무 줄도 고르지 않음
        assert_eq!(pick(None, &titles, &doc), [false; 5]);
        assert_eq!(pick(Some("특약"), &none, &doc), [false; 5]);
        // 제목 단어("특약")로 연 구역은 조 제목에서 닫지 않는다 (예전 동작 그대로), 날짜 줄에서 닫음
        let doc = [
            "특약사항",
            "1. 근로자는 입사 후 노동조합 지부에 가입하였다.",
            "제11조(관할법원)",
            "이 계약에 관한 소송은 회사 소재지 법원으로 한다.",
            "2025년 5월 28일",
            "이 줄은 구역 밖이라 보내지 않는다.",
        ];
        assert_eq!(
            pick(Some("특약"), &titles, &doc),
            [false, true, true, true, false, false]
        );
        // 제목과 본문이 한 줄이면 그 줄도 보냄
        let doc = ["제10조(기타) 근로자는 매주 수요일 오후 병원에 다녀온다는 점을 알렸다."];
        assert_eq!(pick(Some("특약"), &titles, &doc), [true]);
    }

    #[test]
    fn section_word_inside_excluded_word_does_not_open() {
        let none: Vec<String> = Vec::new();
        let exclude = vec!["특약서".to_string()];
        let pick = |exclude: &[String], lines: &[&str]| -> Vec<bool> {
            let mut sel =
                LineSelector::new(&none, &none, Some("특약"), &none).with_section_exclude(exclude);
            lines.iter().map(|l| sel.select(l)).collect()
        };
        // 문서 제목 "…특약서"는 구역을 열지 않는다 → 아래 줄은 트리거가 없으면 보내지 않음
        let title_doc = [
            "근무조건계약특약서",
            "회사와 근로자는 다음과 같이 근무조건을 정한다.",
        ];
        assert_eq!(pick(&exclude, &title_doc), [false, false]);
        // 제외 낱말이 없으면 예전처럼 열림
        assert_eq!(pick(&none, &title_doc), [false, true]);
        // 진짜 제목은 그대로 열림 (같은 줄에 제외 낱말 밖의 "특약"이 있어도 열림)
        for heading in [
            "특약사항",
            "제9조(특약사항)",
            "카. 특약",
            "특약서 외 특약사항",
        ] {
            let doc = [heading, "근로자는 매주 수요일 오후에 조퇴할 수 있다."];
            assert_eq!(pick(&exclude, &doc), [false, true], "{heading}");
        }
    }

    #[test]
    fn trigger_inside_excluded_word_does_not_count() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        let triggers = s(&["쟁의", "정당", "전과"]);
        let exclude = s(&["분쟁의", "정당한", "종전과"]);
        // 제외 낱말 안에서만 걸림 → 트리거 아님
        assert!(!is_triggered("제12조(분쟁의 해결)", &triggers, &exclude));
        assert!(!is_triggered(
            "정당한 사유 없이 종전과 같이",
            &triggers,
            &exclude
        ));
        // 제외 낱말 밖에서 걸림 → 트리거
        assert!(is_triggered("노동쟁의에 참가한 사실", &triggers, &exclude));
        assert!(is_triggered("○○정당 당원", &triggers, &exclude));
        // 같은 줄에 둘 다 있으면 트리거 (유출 방지 우선)
        assert!(is_triggered(
            "분쟁의 원인이 된 쟁의행위",
            &triggers,
            &exclude
        ));
        assert!(is_triggered(
            "정당한 절차로 정당에 가입",
            &triggers,
            &exclude
        ));
        // 제외 목록이 없으면 예전과 같음
        assert!(is_triggered("분쟁의 해결", &triggers, &[]));
        assert!(!is_triggered("근로시간과 휴게", &triggers, &exclude));
    }
}
