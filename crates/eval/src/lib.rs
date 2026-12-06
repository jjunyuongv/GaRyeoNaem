//! 탐지 조합과 평가 지표 (PLAN.md 9~13단계)
//!
//! - [`Pipeline`]: 규칙 팩 → (NER) → (SLM 트리거 청크) → 같은 값 전파
//! - 텍스트 평가: 정답 span의 **글자 90% 이상이 어떤 탐지에든 덮이면 찾음** (가리는 목적이므로 라벨 무관).
//!   정책상 가리지 않는 라벨(SALARY)은 재현율에서 뺌. 참고 항목(attributes)에 걸린 탐지는 중립.
//!   하드네거티브(negatives)에 걸리면 오탐
//! - 비율은 Wilson 95% 신뢰구간과 함께

pub mod column;
pub mod dashboard;
pub mod image;
pub mod issues;
pub mod ocr_quality;
pub mod runlog;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use detect_ner::NerDetector;
pub use detect_rules::TextKind;
pub use detect_slm::ocr_fix::OcrFixClient;
pub use detect_slm::server_ready;
pub use detect_slm::vl::{QWEN_LINE_PROMPT, VlClient};
pub use detect_slm::vlm::VlmClient;
use detect_slm::{SlmClient, SlmStats};
use pii_core::{Detection, DocLabel, Label};
use rulepack::RulePack;
use serde::Serialize;

#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    #[error(transparent)]
    Pack(#[from] rulepack::PackError),
    #[error(transparent)]
    Ner(#[from] detect_ner::NerError),
    #[error(transparent)]
    Slm(#[from] detect_slm::SlmError),
    #[error(transparent)]
    Ocr(#[from] ocr::OcrError),
    #[error("{0}")]
    Other(String),
}

/// NER 결과 중 쓰는 라벨 (비정형)
pub const NER_LABELS: [Label; 2] = [Label::Name, Label::Address];

/// 탐지 조합
pub struct Pipeline {
    pub pack: RulePack,
    pub ner: Option<NerDetector>,
    pub slm: Option<SlmClient>,
    /// PaddleOCR-VL 줄 재읽기 (`run-images --vl`, 팩 `[vl]` 필요 — ISSUE-010 시험). 탐지를 더하기만 한다
    pub vl: Option<VlClient>,
    /// OCR 오인식 보정 탐지 (OCR vs SLM 비교 C1, `run-images --slm-fix`). 탐지를 더하기만 한다
    pub ocr_fix: Option<(OcrFixClient, FixOptions)>,
    /// VLM 직접 추출 (비교 B, `run-images --vlm-direct`) — 켜면 OCR·규칙·NER·서명란을 쓰지 않는다
    pub vlm: Option<(VlmClient, VlmOptions)>,
    /// VLM 줄 읽기 (비교 D, `run-images --vlm-read`): OCR 검출 줄마다 글을 VLM이 다시 읽어 OCR 인식 결과를 바꾼다.
    /// 위치는 OCR 글자 박스를 글자 정렬로 물려받는다 ([`crate::image::vlm_read_page`])
    pub vlm_read: Option<VlClient>,
    /// VLM 줄 읽기 대상: OCR 신뢰도가 이 값 미만인 줄만 (0 = 모든 줄, `run-images --vlm-read-below`)
    pub vlm_read_below: f32,
    /// 다음 탐지 한 번에 쓰는 글자별 표시: 흐리게 읽힌 OCR 줄의 글자인가 ([`Self::mark_low_conf`]).
    /// 흐리게 읽힌 줄에서는 NER 이름을 모양으로 거르지 않는다 — 잘못 읽은 이름 조각이 실제 이름을 덮고 있을 수 있다
    pub low_conf: Option<Vec<bool>>,
}

/// 이 신뢰도 미만으로 읽힌 OCR 줄은 흐리게 읽힌 줄로 본다 (NER 이름 모양 거르기를 하지 않는다)
pub const NER_SHAPE_MIN_CONF: f32 = 0.9;

/// OCR 오인식 보정 탐지 대상 줄 고르기 (비교 실험용 상수 — 채택하면 규칙 팩으로 옮긴다)
#[derive(Debug, Clone, Copy)]
pub struct FixOptions {
    /// 이 신뢰도 미만인 줄만
    pub max_conf: f32,
    /// 숫자처럼 보이는 글자 최소 개수
    pub min_digits: usize,
    /// 숫자가 없어도 이 신뢰도 미만인 한글 문장은 보냄
    pub low_conf: f32,
    /// 쪽당 최대 호출 수 (넘으면 신뢰도 낮은 줄부터)
    pub max_lines: usize,
    /// 가림 사각형 좌우 여백 (글자 높이 배수)
    pub pad_h: f32,
}

impl FixOptions {
    pub const DEFAULT: FixOptions = FixOptions {
        max_conf: 0.95,
        min_digits: 4,
        low_conf: 0.85,
        max_lines: 20,
        pad_h: 0.3,
    };
}

/// VLM 직접 추출 설정
#[derive(Debug, Clone, Copy)]
pub struct VlmOptions {
    /// VLM에 보내는 쪽 이미지 긴 변 (px). 예비 시험: 1600에서 쪽당 약 23초, 원본(2339)에서 56초
    pub long_side: u32,
    /// 상자 여백 (원본 px)
    pub pad_px: f32,
}

impl VlmOptions {
    pub const DEFAULT: VlmOptions = VlmOptions {
        long_side: 1600,
        pad_px: 6.0,
    };
}

/// 문서 하나의 탐지 시간 (초)
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct DetectTiming {
    pub rules: f64,
    pub ner: f64,
    pub slm: f64,
    pub slm_calls: usize,
    pub slm_dropped: usize,
    pub slm_multi: usize,
}

impl Pipeline {
    pub fn new(
        pack_path: &Path,
        ner_dir: Option<&Path>,
        slm_url: Option<&str>,
    ) -> Result<Self, EvalError> {
        let pack = RulePack::load(pack_path)?;
        let ner = match ner_dir {
            Some(d) => Some(NerDetector::load(d, &ocr::ort_environment()?)?),
            None => None,
        };
        let slm = match slm_url {
            Some(u) => Some(
                SlmClient::new(u, pack.slm.triggers.clone(), pack.slm.generic.clone())?
                    .with_trigger_exclude(pack.slm.trigger_exclude.clone())
                    .with_section_titles(pack.slm.section_titles.clone())
                    .with_section_exclude(pack.slm.section_exclude.clone()),
            ),
            None => None,
        };
        Ok(Pipeline {
            pack,
            ner,
            slm,
            vl: None,
            ocr_fix: None,
            vlm: None,
            vlm_read: None,
            vlm_read_below: 0.0,
            low_conf: None,
        })
    }

    /// 텍스트 → 탐지 (원문 글자 위치). `kind`는 규칙 팩 `sentence` 문맥의 구간 (텍스트 문서 / OCR 쪽 텍스트)
    pub fn detect(
        &mut self,
        text: &str,
        kind: TextKind,
    ) -> Result<(Vec<Detection>, DetectTiming), EvalError> {
        let (raw, t) = self.detect_raw(text, kind)?;
        Ok((self.apply_policy(text, raw), t))
    }

    /// 다음 탐지에 쓸 표시를 남긴다: 쪽 글의 글자마다 그 글자가 흐리게 읽힌 OCR 줄에 있는가
    pub fn mark_low_conf(&mut self, line_of: &[usize], lines: &[ocr::OcrLine]) {
        self.low_conf = Some(
            line_of
                .iter()
                .map(|&li| lines.get(li).is_some_and(|l| l.confidence < NER_SHAPE_MIN_CONF))
                .collect(),
        );
    }

    /// 정책 적용 전 탐지 (규칙·NER·SLM). 정책([`Self::apply_policy`])만 바꿔 다시 가릴 때 탐지를 되풀이하지 않도록
    /// 나눠 둔다 (`serve` 화면의 종류 켜기·끄기)
    pub fn detect_raw(
        &mut self,
        text: &str,
        kind: TextKind,
    ) -> Result<(Vec<Detection>, DetectTiming), EvalError> {
        let mut t = DetectTiming::default();
        let t0 = Instant::now();
        let mut found = detect_rules::detect_in(&self.pack, text, kind);
        t.rules = t0.elapsed().as_secs_f64();
        // 한 번 쓰고 비운다 (다음 탐지는 다른 글이다)
        let low = self.low_conf.take();
        if let Some(ner) = &mut self.ner {
            let t0 = Instant::now();
            // NER은 비정형(이름·주소)만 쓴다. 정형 번호는 규칙+검증기가 맡음 — NER은 회사 대표번호·법인번호까지
            // PHONE·RRN으로 잡아 하드네거티브 오탐이 커짐 (개발용 세트 확인, PLAN.md 10단계 메모)
            let chars: Vec<char> = text.chars().collect();
            let pack = &self.pack;
            // NER 이름은 칸 단위로 다듬는다 (팩 ner_cells): 탭을 넘은 탐지를 나누고 칸 앞의 키를 뗀다
            let ner_found: Vec<Detection> = ner
                .detect(text)?
                .into_iter()
                .flat_map(|d| {
                    if d.label == Label::Address {
                        let end = pack.ner_address_end(&chars, d.start.0, d.end.0);
                        // 앞의 시·도 이름까지 넓힌다 (팩 address_head): "주소대구 중구 동성 56"에서 "중구"부터 잡힌 것
                        let start = if pack.name_filter.address_head {
                            rulepack::address::head(&chars, d.start.0)
                        } else {
                            d.start.0
                        };
                        // 칸 이름부터 잡혔으면 칸 이름 뒤에서 시작 (팩 ner_key_strip): "주소서울서초구 동광로 135"
                        let start = pack.after_key(&chars, start, end, Label::Address);
                        return vec![Detection {
                            start: pii_core::CharOffset(start),
                            end: pii_core::CharOffset(end),
                            ..d
                        }];
                    }
                    // 흐리게 읽힌 줄의 이름은 다듬지 않는다 (잘못 읽힌 글의 쉼표·괄호는 믿을 수 없다 —
                    // dev5_s53 s53_0035: 손글씨 "오은진(자매)"가 "오진우자,010…"으로 읽힘)
                    let shaky = low
                        .as_ref()
                        .is_some_and(|m| m.get(d.start.0).copied().unwrap_or(false));
                    if d.label != Label::Name || shaky {
                        return vec![d];
                    }
                    pack.ner_name_cells(&chars, d.start.0, d.end.0)
                        .into_iter()
                        .map(|(a, b)| Detection {
                            // 탭으로 나뉜 칸 이름의 뒤쪽 글자 떼기 (팩 ner_key_strip): "성(탭)명박은영"
                            start: pii_core::CharOffset(pack.after_key(&chars, a, b, Label::Name)),
                            end: pii_core::CharOffset(b),
                            ..d.clone()
                        })
                        .collect()
                })
                .collect();
            found.extend(ner_found.into_iter().filter(|d| {
                let v: String = chars[d.start.0.min(chars.len())..d.end.0.min(chars.len())]
                    .iter()
                    .collect();
                // 바로 뒤에 붙은 글자 (긴 낱말의 앞부분인지 볼 때 쓴다)
                let next = chars.get(d.end.0).copied().filter(|c| !c.is_whitespace());
                // 흐리게 읽힌 줄의 글은 모양이 이름 같지 않아도 둔다 (개발용 세트 dev_s41 s41_0017: "안성호"가
                // "삭성아"로 읽혔고 NER이 잡은 "삭성"이 그 이름을 덮고 있었다)
                let shaky = low
                    .as_ref()
                    .is_some_and(|m| m.get(d.start.0).copied().unwrap_or(false));
                let not_name = if pack.is_ner_name_junk(&v) {
                    true
                } else if shaky {
                    pack.is_not_a_name(&v)
                } else {
                    pack.is_not_a_ner_name(&v, next)
                };
                let not_address =
                    d.label == Label::Address && !shaky && pack.is_not_a_ner_address(&v);
                NER_LABELS.contains(&d.label)
                    && !(d.label == Label::Name && not_name)
                    && !not_address
            }));
            t.ner = t0.elapsed().as_secs_f64();
        }
        // 낱말마다 끊겨 읽힌 주소 (팩 address_head). 이미 찾은 주소가 앞부분까지 덮고 있으면 더하지 않는다
        if self.pack.name_filter.address_head {
            let chars: Vec<char> = text.chars().collect();
            for (a, b) in rulepack::address::broken_rows(&chars) {
                let covered = found
                    .iter()
                    .any(|d| d.label == Label::Address && d.start.0 <= a && d.end.0 >= b);
                if !covered {
                    found.push(Detection {
                        label: Label::Address,
                        start: pii_core::CharOffset(a),
                        end: pii_core::CharOffset(b),
                        detector: pii_core::Detector::Rule,
                    });
                }
            }
            // 번지에서 끊긴 꼬리("번길61", ", 339호")까지
            for d in found.iter_mut().filter(|d| d.label == Label::Address) {
                d.end = pii_core::CharOffset(rulepack::address::tail(&chars, d.end.0));
            }
        }
        // SLM은 민감정보만 찾는다. 정책이 민감정보를 하나도 가리지 않으면 부르지 않는다 (결과가 모두 버려진다)
        if let Some(slm) = self.slm.as_ref().filter(|_| self.masks_sensitive()) {
            let (d, s): (Vec<Detection>, SlmStats) = slm.detect(text)?;
            found.extend(d);
            t.slm = s.seconds;
            t.slm_calls = s.calls;
            t.slm_dropped = s.dropped;
            t.slm_multi = s.multi;
        }
        Ok((found, t))
    }

    /// 지금 정책이 민감정보(건강·노조·전과·종교·정치)를 하나라도 가리는가
    pub fn masks_sensitive(&self) -> bool {
        SENSITIVE.iter().any(|&l| self.pack.masks(l))
    }

    /// 민감정보 다섯 라벨을 한꺼번에 켜거나 끈다 (팩 `[policy] off`를 덮어씀, 다른 라벨은 그대로)
    pub fn set_sensitive(&mut self, on: bool) {
        let off = &mut self.pack.policy.off;
        off.retain(|l| !SENSITIVE.contains(l));
        if !on {
            off.extend(SENSITIVE);
        }
    }

    /// SLM 탐지만 따로 (민감정보를 나중에 켰을 때 — `serve` 화면). SLM이 없으면 빈 목록
    pub fn detect_sensitive(&self, text: &str) -> Result<Vec<Detection>, EvalError> {
        match &self.slm {
            Some(slm) => Ok(slm.detect(text)?.0),
            None => Ok(Vec::new()),
        }
    }

    /// 정책 적용: 가리지 않는 라벨(예: SALARY)을 빼고 같은 값 전파를 더한다
    pub fn apply_policy(&self, text: &str, mut found: Vec<Detection>) -> Vec<Detection> {
        found.retain(|d| self.pack.masks(d.label));
        let extra = detect_rules::propagate(&self.pack, text, &found);
        found.extend(extra);
        found
    }
}

/// Wilson 95% 신뢰구간 (k/n)
pub fn wilson(k: usize, n: usize) -> (f64, f64, f64) {
    if n == 0 {
        return (f64::NAN, f64::NAN, f64::NAN);
    }
    let (k, n) = (k as f64, n as f64);
    let p = k / n;
    let z = 1.96f64;
    let denom = 1.0 + z * z / n;
    let centre = (p + z * z / (2.0 * n)) / denom;
    let half = z * ((p * (1.0 - p) / n) + z * z / (4.0 * n * n)).sqrt() / denom;
    (p, (centre - half).max(0.0), (centre + half).min(1.0))
}

/// 비율 + 구간
#[derive(Debug, Clone, Default, Serialize)]
pub struct Rate {
    pub k: usize,
    pub n: usize,
    pub p: f64,
    pub lo: f64,
    pub hi: f64,
}

impl Rate {
    pub fn new(k: usize, n: usize) -> Self {
        let (p, lo, hi) = wilson(k, n);
        Rate { k, n, p, lo, hi }
    }

    pub fn fmt_pct(&self) -> String {
        if self.n == 0 {
            "-".into()
        } else {
            format!(
                "{:.1}% ({}/{}, {:.1}~{:.1})",
                self.p * 100.0,
                self.k,
                self.n,
                self.lo * 100.0,
                self.hi * 100.0
            )
        }
    }
}

/// 글자 범위 [s, e)를 탐지들이 덮는 비율 (공백 제외)
pub fn char_coverage(text: &[char], s: usize, e: usize, dets: &[Detection]) -> f64 {
    let idx: Vec<usize> = (s..e.min(text.len()))
        .filter(|&i| !text[i].is_whitespace())
        .collect();
    if idx.is_empty() {
        return 1.0;
    }
    let covered = idx
        .iter()
        .filter(|&&i| dets.iter().any(|d| d.start.0 <= i && i < d.end.0))
        .count();
    covered as f64 / idx.len() as f64
}

/// 하드네거티브 종류 (source 접미사, 예: `n065:PUBLIC_REP` → PUBLIC_REP)
pub fn negative_kind(source: &str) -> String {
    source.rsplit(':').next().unwrap_or(source).to_string()
}

/// 13자리 하드네거티브 (주민번호 모양)인가
pub fn is_13digit_negative(kind: &str) -> bool {
    matches!(kind, "RRN_INVALID" | "DOC_NO13" | "CORP_NO")
}

/// 텍스트 평가 누적
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct TextEval {
    pub docs: usize,
    /// 라벨 → (찾음, 전체)
    pub recall: BTreeMap<String, (usize, usize)>,
    /// 라벨 → 그 라벨로 맞게 찾은 수 (라벨까지 맞음)
    pub label_correct: BTreeMap<String, usize>,
    /// 가림 문자가 섞인 RRN·FRN 정답만 따로 (라벨 → (찾음, 전체)) — 규칙 팩 0.2.0 부분 가림 확인용
    #[serde(default)]
    pub masked_recall: BTreeMap<String, (usize, usize)>,
    /// 하드네거티브 종류 → (가림, 전체)
    pub negatives: BTreeMap<String, (usize, usize)>,
    /// 탐지 수: 정답과 겹침 / 참고 항목만 / 그 밖 (오탐)
    pub det_true: usize,
    pub det_neutral: usize,
    pub det_false: usize,
    /// 오탐 탐지기별
    pub false_by_detector: BTreeMap<String, usize>,
    pub seconds_total: f64,
    pub timing: DetectTiming,
}

impl TextEval {
    pub fn add(
        &mut self,
        label: &DocLabel,
        dets: &[Detection],
        pack: &RulePack,
        t: &DetectTiming,
        secs: f64,
    ) {
        self.docs += 1;
        self.seconds_total += secs;
        self.timing.rules += t.rules;
        self.timing.ner += t.ner;
        self.timing.slm += t.slm;
        self.timing.slm_calls += t.slm_calls;
        self.timing.slm_dropped += t.slm_dropped;
        self.timing.slm_multi += t.slm_multi;
        let text: Vec<char> = label.text.chars().collect();
        for s in &label.spans {
            if !pack.masks(s.label) {
                continue;
            }
            let name = label_key(s.label);
            let hit = char_coverage(&text, s.start.0, s.end.0, dets) >= 0.9;
            let e = self.recall.entry(name.clone()).or_default();
            e.0 += usize::from(hit);
            e.1 += 1;
            if matches!(s.label, Label::Rrn | Label::Frn)
                && s.value
                    .chars()
                    .any(|c| detect_rules::MASK_CHARS.contains(&c))
            {
                let e = self.masked_recall.entry(name.clone()).or_default();
                e.0 += usize::from(hit);
                e.1 += 1;
            }
            if dets
                .iter()
                .any(|d| d.label == s.label && d.overlaps(s.start.0, s.end.0))
            {
                *self.label_correct.entry(name).or_default() += 1;
            }
        }
        for n in &label.negatives {
            let kind = negative_kind(&n.source);
            let hit = dets.iter().any(|d| d.overlaps(n.start.0, n.end.0));
            let e = self.negatives.entry(kind).or_default();
            e.0 += usize::from(hit);
            e.1 += 1;
        }
        for d in dets {
            let gold = label.spans.iter().any(|s| d.overlaps(s.start.0, s.end.0));
            let attr = label
                .attributes
                .iter()
                .any(|a| d.overlaps(a.start.0, a.end.0));
            if gold {
                self.det_true += 1;
            } else if attr {
                self.det_neutral += 1;
            } else {
                self.det_false += 1;
                *self
                    .false_by_detector
                    .entry(format!("{:?}", d.detector).to_lowercase())
                    .or_default() += 1;
            }
        }
    }

    pub fn label_rate(&self, l: Label) -> Rate {
        let (k, n) = self.recall.get(&label_key(l)).copied().unwrap_or_default();
        Rate::new(k, n)
    }

    pub fn group_rate(&self, labels: &[Label]) -> Rate {
        let (mut k, mut n) = (0, 0);
        for l in labels {
            let (a, b) = self.recall.get(&label_key(*l)).copied().unwrap_or_default();
            k += a;
            n += b;
        }
        Rate::new(k, n)
    }

    pub fn negative_rate(&self) -> Rate {
        let (k, n) = self
            .negatives
            .values()
            .fold((0, 0), |a, (k, n)| (a.0 + k, a.1 + n));
        Rate::new(k, n)
    }

    pub fn negative_rate_13(&self) -> Rate {
        let (k, n) = self
            .negatives
            .iter()
            .filter(|(kind, _)| is_13digit_negative(kind))
            .fold((0, 0), |a, (_, (k, n))| (a.0 + k, a.1 + n));
        Rate::new(k, n)
    }

    pub fn precision(&self) -> Rate {
        Rate::new(self.det_true, self.det_true + self.det_false)
    }
}

pub fn label_key(l: Label) -> String {
    serde_json::to_value(l)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{l:?}"))
}

/// 판정 기준의 라벨 묶음
pub const STRUCTURED: [Label; 7] = [
    Label::Rrn,
    Label::Frn,
    Label::Passport,
    Label::DriverLicense,
    Label::Phone,
    Label::Email,
    Label::Account,
];
pub const NAME_ADDRESS: [Label; 2] = [Label::Name, Label::Address];
pub const SENSITIVE: [Label; 5] = [
    Label::Health,
    Label::Union,
    Label::Criminal,
    Label::Religion,
    Label::Political,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wilson_matches_known_value() {
        // 990/1000 → 약 98.2%~99.5%
        let (p, lo, hi) = wilson(990, 1000);
        assert!((p - 0.99).abs() < 1e-9);
        assert!(
            (lo - 0.9817).abs() < 0.001 && (hi - 0.9946).abs() < 0.001,
            "{lo} {hi}"
        );
    }

    #[test]
    fn sensitive_labels_switch_together() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/rulepacks/kr-contract-0.3.0.toml");
        let mut p = Pipeline::new(&pack, None, None).unwrap();
        // 0.3.0은 민감정보와 사업자등록번호를 가리지 않는다
        assert!(!p.masks_sensitive() && !p.pack.masks(Label::BizNo));
        p.set_sensitive(true);
        assert!(SENSITIVE.iter().all(|&l| p.pack.masks(l)));
        assert!(!p.pack.masks(Label::BizNo), "다른 라벨은 그대로");
        p.set_sensitive(false);
        p.set_sensitive(false);
        assert!(!p.masks_sensitive());
        assert_eq!(p.pack.policy.off.len(), 6, "두 번 꺼도 겹쳐 들어가지 않음");
    }
}
