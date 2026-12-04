//! 이미지·PDF 경로 엔드투엔드 평가 (PLAN.md 13단계 E5a·E5b)
//!
//! 문서마다: (D0) PDF 텍스트 레이어 + 래스터 / (D1~D4) OCR → 탐지 → 서명란 → 마스킹 → 정답 박스와 비교
//! - **유출률 (주 지표)**: 정답 PII 박스마다 마스크 면적 비율 < 90%면 그 span 유출 (정책상 가리지 않는 라벨 제외).
//!   두 줄로 보고: **기존 범위**(새로 가림 대상이 된 [`ADDED_SCOPE`] 제외 — 0.1.0 시절과 비교 가능) / **SALARY 포함**
//! - 서명란 커버리지: 근로자·친권자 서명·도장·지장 박스가 90% 이상 가려진 비율. 사업주(정책상 끔)는 50% 이상 가려졌으면 "과잉"
//! - 오탐: 하드네거티브 박스가 50% 이상 가려지면 오탐. 참고 항목은 중립
//! - PII 값 CER: 정답 PII 값 박스 안에서 OCR이 읽은 글자와 정답의 편집 거리 / 정답 글자 수 ([`crate::ocr_quality`])
//! - 시간: 쪽당·문서당 처리 시간 (OCR·추출 / 탐지 / 서명란·마스킹), 파일 저장·채점 시간은 제외

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use image::RgbImage;
use ocr::{OcrEngine, OcrPage};
use pii_core::{BoxLabel, Detection, DocLabel, Label};
use serde::Serialize;

use crate::{EvalError, Pipeline, Rate, label_key};

/// 쪽 처리 단계 (시간 측정용, 순서 고정 — 값은 시간만)
pub const STAGES: [&str; 11] = [
    "전처리",
    "OCR 검출",
    "OCR 인식",
    "재인식",
    "규칙",
    "NER",
    "SLM",
    "서명 탐지",
    "마스킹",
    "저장",
    "VL",
];

/// 쪽 하나의 단계별 시간(초, [`STAGES`] 순서)
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PageTimes(pub [f64; 11]);

impl PageTimes {
    pub const PRE: usize = 0;
    pub const DET: usize = 1;
    pub const REC: usize = 2;
    pub const REREAD: usize = 3;
    pub const RULES: usize = 4;
    pub const NER: usize = 5;
    pub const SLM: usize = 6;
    pub const SIGN: usize = 7;
    pub const MASK: usize = 8;
    pub const SAVE: usize = 9;
    /// PaddleOCR-VL 줄 재읽기 + 그 글의 탐지 (`--vl`일 때만)
    pub const VL: usize = 10;

    pub fn add(&mut self, o: &PageTimes) {
        for (a, b) in self.0.iter_mut().zip(o.0) {
            *a += b;
        }
    }
}

/// 평균·p95 (빈 목록이면 0)
pub fn mean_p95(v: &[f64]) -> [f64; 2] {
    if v.is_empty() {
        return [0.0, 0.0];
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let i = ((s.len() as f64 * 0.95).ceil() as usize).clamp(1, s.len()) - 1;
    [s.iter().sum::<f64>() / s.len() as f64, s[i]]
}

/// 규칙 팩 0.2.0에서 새로 가림 대상이 된 라벨 — 유출률을 "기존 범위"와 "포함" 두 줄로 나눠 보고한다
pub const ADDED_SCOPE: [Label; 1] = [Label::Salary];

/// 난이도별 집계
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct DiffStats {
    pub docs: usize,
    pub pages: usize,
    pub spans: usize,
    pub leaked: usize,
    /// 라벨 → (유출, 전체)
    pub by_label: BTreeMap<String, (usize, usize)>,
    /// OCR(또는 PDF 텍스트)에 PII 값이 온전히 나온 span 수 (마스킹 상한)
    pub value_in_text: usize,
    pub sign_boxes: usize,
    pub sign_covered: usize,
    pub employer_sign_boxes: usize,
    pub employer_sign_masked: usize,
    pub negatives: usize,
    pub negatives_masked: usize,
    /// 실패 유형 → 건수
    pub failures: BTreeMap<String, usize>,
    pub page_secs: Vec<f64>,
    pub doc_secs: Vec<f64>,
    pub extract_secs: f64,
    pub detect_secs: f64,
    pub mask_secs: f64,
    pub slm_calls: usize,
    /// PII 값 CER (정답 박스 기준, [`crate::ocr_quality`]): (편집 수, 정답 글자 수). 이전 실행 기록에는 없음
    #[serde(default)]
    pub cer: (usize, usize),
    /// 그중 손글씨 값
    #[serde(default)]
    pub cer_hand: (usize, usize),
    /// 단계 이름([`STAGES`]) → 쪽마다 시간(초). 이 측정이 생기기 전 실행 기록에는 없음
    #[serde(default)]
    pub stage_secs: BTreeMap<String, Vec<f64>>,
    /// 쪽마다 마스크 사각형(서명란 제외) 높이의 표준편차(px) — 박스 모양이 들쭉날쭉한 정도
    #[serde(default)]
    pub box_h_std: Vec<f64>,
    /// PaddleOCR-VL 호출 수·시간 (`--vl`일 때만)
    #[serde(default)]
    pub vl_calls: usize,
    #[serde(default)]
    pub vl_secs: f64,
    /// OCR 오인식 보정 탐지 (`--slm-fix`, 비교 C1): 호출 수·시간·가림에 쓴 span 수·줄에서 못 찾아 버린 span 수
    #[serde(default)]
    pub fix_calls: usize,
    #[serde(default)]
    pub fix_secs: f64,
    #[serde(default)]
    pub fix_spans: usize,
    #[serde(default)]
    pub fix_dropped: usize,
    /// VLM 직접 추출 (`--vlm-direct`, 비교 B): 호출 수·시간·상자 수
    #[serde(default)]
    pub vlm_calls: usize,
    #[serde(default)]
    pub vlm_secs: f64,
    #[serde(default)]
    pub vlm_items: usize,
    /// VLM 줄 읽기 (`--vlm-read`, 비교 D): 호출 수·시간·글이 바뀐 줄·출력이 비정상이라 OCR 글을 둔 줄
    #[serde(default)]
    pub vread_calls: usize,
    #[serde(default)]
    pub vread_secs: f64,
    #[serde(default)]
    pub vread_changed: usize,
    #[serde(default)]
    pub vread_kept: usize,
    /// VLM 줄 읽기에서 OCR 신뢰도가 기준 이상이라 보내지 않은 줄 수
    #[serde(default)]
    pub vread_skipped: usize,
    /// 유출·오탐 사례 (문서·쪽·span/하드네거티브 번호·라벨·실패 유형·출처 — 값 없음). 실행 간 사례 비교용
    #[serde(default)]
    pub cases: Vec<CaseRow>,
}

/// 유출·오탐 사례 한 줄 (값 원문 없음)
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct CaseRow {
    pub doc: String,
    /// 1부터
    pub page: u32,
    /// "유출" / "오탐"
    pub kind: String,
    /// span 번호(유출) / 하드네거티브 번호(오탐)
    pub id: u32,
    /// 라벨(유출) / 하드네거티브 종류(오탐)
    pub label: String,
    /// 실패 유형(유출) / 가장 많이 덮은 사각형 출처(오탐)
    pub detail: String,
    #[serde(default)]
    pub hand: bool,
    /// 박스 부분 가림이면 그 모양 (원인 분류용)
    #[serde(default)]
    pub partial: Option<PartialInfo>,
}

/// 박스 부분 가림 사례의 모양 (정답 박스 기준, 값 없음)
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct PartialInfo {
    /// 정답 박스 수 (2 이상이면 줄바꿈된 값)와 그중 90% 이상 가린 박스 수
    pub boxes: usize,
    pub boxes_full: usize,
    /// 박스별 가림 비율의 최솟값
    pub min_cov: f64,
    /// 안 가린 표본점 중 OCR 줄 박스 안에 있는 비율 (낮으면 값이 OCR 줄 밖으로 나감)
    pub uncov_in_ocr: f64,
    /// 안 가린 표본점의 박스 안 상대 위치 평균 (0 = 왼쪽·위, 1 = 오른쪽·아래)
    pub uncov_x: f64,
    pub uncov_y: f64,
    /// 정답 박스 높이 / 겹친 OCR 줄 높이 중앙값 (없으면 0)
    pub h_ratio: f64,
    /// 서명란 영역과 겹침
    pub sign_overlap: bool,
    /// 정답 박스와 겹친 마스크 사각형 출처
    pub srcs: Vec<String>,
    /// 겹친 OCR 줄 신뢰도 최솟값 (없으면 None)
    pub ocr_conf: Option<f32>,
}

impl DiffStats {
    /// 쪽 하나의 단계별 시간 기록
    pub fn push_times(&mut self, t: &PageTimes) {
        for (name, v) in STAGES.iter().zip(t.0) {
            self.stage_secs
                .entry((*name).to_string())
                .or_default()
                .push(v);
        }
    }

    /// 단계 → [평균, p95] (기록이 있는 단계만, [`STAGES`] 순서는 호출하는 쪽에서)
    pub fn stage_summary(&self) -> BTreeMap<String, [f64; 2]> {
        self.stage_secs
            .iter()
            .map(|(k, v)| (k.clone(), mean_p95(v)))
            .collect()
    }

    /// PII 값 CER (편집 수 / 정답 글자 수). 채점한 글자가 없으면 None
    pub fn cer_rate(&self) -> Option<f64> {
        (self.cer.1 > 0).then(|| self.cer.0 as f64 / self.cer.1 as f64)
    }

    /// [`ADDED_SCOPE`] 라벨의 (유출, 전체)
    fn added_scope(&self) -> (usize, usize) {
        ADDED_SCOPE
            .iter()
            .filter_map(|l| self.by_label.get(&label_key(*l)))
            .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
    }

    /// 유출률 — 기존 범위 (SALARY 제외)
    pub fn leak_base(&self) -> Rate {
        let (k, n) = self.added_scope();
        Rate::new(self.leaked - k, self.spans - n)
    }

    /// 유출률 — SALARY 포함. SALARY를 채점하지 않은 실행(0.1.0 팩)이면 None
    pub fn leak_all(&self) -> Option<Rate> {
        (self.added_scope().1 > 0).then(|| Rate::new(self.leaked, self.spans))
    }
}

/// 볼록 사각형 안의 점인가
fn in_quad(q: &[[f32; 2]; 4], x: f32, y: f32) -> bool {
    let mut sign = 0.0f32;
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        let c = (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]);
        if c.abs() < 1e-6 {
            continue;
        }
        if sign == 0.0 {
            sign = c.signum();
        } else if c.signum() != sign {
            return false;
        }
    }
    true
}

/// 정답 박스(4점)가 사각형들에 덮인 면적 비율 (격자 표본)
pub fn quad_coverage(q: &[[f32; 2]; 4], rects: &[[f32; 4]]) -> f64 {
    let xs = q.iter().map(|p| p[0]);
    let ys = q.iter().map(|p| p[1]);
    let (x0, x1) = (
        xs.clone().fold(f32::MAX, f32::min),
        xs.fold(f32::MIN, f32::max),
    );
    let (y0, y1) = (
        ys.clone().fold(f32::MAX, f32::min),
        ys.fold(f32::MIN, f32::max),
    );
    let step = ((x1 - x0).min(y1 - y0) / 8.0).clamp(0.5, 4.0);
    let (mut inside, mut covered) = (0usize, 0usize);
    let mut y = y0 + step / 2.0;
    while y < y1 {
        let mut x = x0 + step / 2.0;
        while x < x1 {
            if in_quad(q, x, y) {
                inside += 1;
                if rects
                    .iter()
                    .any(|r| r[0] <= x && x <= r[2] && r[1] <= y && y <= r[3])
                {
                    covered += 1;
                }
            }
            x += step;
        }
        y += step;
    }
    if inside == 0 {
        return 1.0;
    }
    covered as f64 / inside as f64
}

fn flat(s: &str) -> String {
    pii_core::Normalized::new(s)
        .text
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

fn bbox(q: &[[f32; 2]; 4]) -> [f32; 4] {
    let xs = q.iter().map(|p| p[0]);
    let ys = q.iter().map(|p| p[1]);
    [
        xs.clone().fold(f32::MAX, f32::min),
        ys.clone().fold(f32::MAX, f32::min),
        xs.fold(f32::MIN, f32::max),
        ys.fold(f32::MIN, f32::max),
    ]
}

fn intersects(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// 쪽 하나 처리 결과 (마스크 사각형 + 쪽 텍스트)
pub struct PageRun {
    pub masked: RgbImage,
    pub rects: Vec<[f32; 4]>,
    pub text: OcrPage,
    pub page_text: String,
    pub detections: Vec<Detection>,
    /// 가린 서명란 영역 (진단용)
    pub sign_rects: Vec<[f32; 4]>,
    /// `rects`와 같은 순서의 출처 (탐지 라벨/탐지기·서명란·필드 라벨·빈 값 라벨) — 오탐 원인 진단용
    pub rect_sources: Vec<String>,
    /// 이 함수 안 단계 시간 (규칙·NER·SLM·서명 탐지·마스킹)
    pub times: PageTimes,
}

/// 사각형 안 잉크(휘도 < 140) 중 색 잉크(채널 차이 > 60, 붉은색 제외) 비율
fn color_ink_frac(img: &RgbImage, r: [f32; 4]) -> f32 {
    let (w, h) = img.dimensions();
    let x0 = r[0].max(0.0) as u32;
    let y0 = r[1].max(0.0) as u32;
    let x1 = (r[2].max(0.0) as u32).min(w);
    let y1 = (r[3].max(0.0) as u32).min(h);
    let (mut dark, mut color) = (0usize, 0usize);
    for y in y0..y1 {
        for x in x0..x1 {
            let [pr, pg, pb] = img.get_pixel(x, y).0;
            let lum = (299 * u32::from(pr) + 587 * u32::from(pg) + 114 * u32::from(pb)) / 1000;
            if lum >= 140 {
                continue;
            }
            dark += 1;
            let mx = pr.max(pg).max(pb);
            let mn = pr.min(pg).min(pb);
            let red = pr > pg.saturating_add(60) && pr > pb.saturating_add(60);
            if mx - mn > 60 && !red {
                color += 1;
            }
        }
    }
    if dark == 0 {
        0.0
    } else {
        color as f32 / dark as f32
    }
}

/// VL 줄 재읽기 대상 (팩 `[vl]`): 신뢰도 < max_conf + 손글씨로 판단 + 필드 값 자리·잉크 묶음과 겹침.
/// 많으면 신뢰도 낮은 줄부터 `max_lines`개 (줄 번호 오름차순으로 돌려줌)
pub fn vl_targets(
    img: &RgbImage,
    page: &OcrPage,
    regions: &[[f32; 4]],
    v: &rulepack::VlDef,
) -> Vec<usize> {
    let Some(hh) = detect_seal::ink::std_line_h(page, 0.9) else {
        return Vec::new();
    };
    let area = |a: [f32; 4]| (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
    let mut cand: Vec<(f32, usize)> = page
        .lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            if l.confidence >= v.max_conf {
                return None;
            }
            let r = bbox(&l.poly);
            let hand = detect_seal::ink::left_h(l) >= v.hand_min_h * hh
                || color_ink_frac(img, r) >= v.hand_color_frac;
            let hit = regions.iter().any(|g| {
                let iw = (r[2].min(g[2]) - r[0].max(g[0])).max(0.0);
                let ih = (r[3].min(g[3]) - r[1].max(g[1])).max(0.0);
                iw * ih >= v.overlap * area(r).min(area(*g)).max(1.0)
            });
            (hand && hit).then_some((l.confidence, i))
        })
        .collect();
    cand.sort_by(|a, b| a.0.total_cmp(&b.0));
    cand.truncate(v.max_lines);
    let mut out: Vec<usize> = cand.into_iter().map(|x| x.1).collect();
    out.sort_unstable();
    out
}

/// 줄 글에서 공백 무시하고 `val`과 같은 부분의 (첫 글자, 끝 글자) 줄 위치
fn find_flat(text: &str, val: &[char]) -> Vec<(usize, usize)> {
    let core: Vec<(usize, char)> = text
        .chars()
        .enumerate()
        .filter(|(_, c)| !c.is_whitespace())
        .collect();
    if val.is_empty() || core.len() < val.len() {
        return Vec::new();
    }
    (0..=core.len() - val.len())
        .filter(|&s| {
            core[s..s + val.len()]
                .iter()
                .map(|x| x.1)
                .eq(val.iter().copied())
        })
        .map(|s| (core[s].0, core[s + val.len() - 1].0))
        .collect()
}

/// 사용자 입력 글 찾기: 줄 글에서 공백 무시·대소문자 무시로 `term`과 같은 부분의 (첫 글자, 끝 글자) 줄 위치
pub fn find_term(text: &str, term: &str) -> Vec<(usize, usize)> {
    let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
    let val: Vec<char> = term
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(fold)
        .collect();
    let line: String = text.chars().map(fold).collect();
    if line.chars().count() != text.chars().count() {
        return find_flat(text, &val);
    }
    find_flat(&line, &val)
}

/// 쪽 하나: 탐지 → 서명란 → 마스킹 (시간 기록)
pub fn process_page(
    pipe: &mut Pipeline,
    image: &RgbImage,
    text: OcrPage,
    stats: &mut DiffStats,
) -> Result<PageRun, EvalError> {
    let t = Instant::now();
    let pt = mask::page_text(&text);
    pipe.mark_low_conf(&pt.line_of, &text.lines);
    let (dets, timing) = pipe.detect(&pt.text, crate::TextKind::OcrLines)?;
    stats.detect_secs += t.elapsed().as_secs_f64();
    stats.slm_calls += timing.slm_calls;
    mask_page(pipe, image, text, dets, &timing, &[], stats)
}

/// 규격을 맞출 때 쓰는 박스 종류. OCR 글자 박스에서 나온 것은 Text, 잉크(적힌 범위)에서 나온 것은 Ink,
/// 그 가운데 서명 꼬리를 따라 넓혀도 되는 것(서명란·잉크)은 Stroke
fn box_kind(src: &str) -> detect_seal::fit::BoxKind {
    use detect_seal::fit::BoxKind;
    if src == "서명란" || src.starts_with("잉크 ") {
        BoxKind::Stroke
    } else if ["빈 값 ", "서명 줄 이름 ", "전화 칸 "]
        .iter()
        .any(|p| src.starts_with(p))
    {
        BoxKind::Ink
    } else {
        BoxKind::Text
    }
}

/// 번호만 가리는 라벨 (팩 `[fields] number_only`): 규칙이 번호를 찾은 행에서는 같은 라벨의 짐작 사각형(필드·빈 값·잉크)을
/// 번호 탐지의 왼쪽 끝에서 자른다. 통째로 탐지 왼쪽에 놓인 사각형은 그대로 둔다 (같은 행의 다른 값일 수 있다)
fn cut_before_number(rects: &mut [[f32; 4]], sources: &[String], labels: &[String]) {
    for label in labels {
        let dets: Vec<[f32; 4]> = rects
            .iter()
            .zip(sources)
            .filter(|(_, s)| s.as_str() == format!("탐지 {label}/Rule"))
            .map(|(r, _)| *r)
            .collect();
        for (r, s) in rects.iter_mut().zip(sources) {
            let guess = ["필드 ", "빈 값 ", "잉크 "]
                .iter()
                .any(|p| s.strip_prefix(p) == Some(label.as_str()));
            if !guess {
                continue;
            }
            // 같은 행에서 이 사각형 안에서 시작하는 번호 가운데 가장 왼쪽
            let x = dets
                .iter()
                .filter(|d| {
                    let o = r[3].min(d[3]) - r[1].max(d[1]);
                    o >= 0.5 * (r[3] - r[1]).min(d[3] - d[1]) && r[0] < d[0] && d[0] < r[2]
                })
                .map(|d| d[0])
                .fold(f32::INFINITY, f32::min);
            if x.is_finite() {
                r[0] = x;
            }
        }
    }
}

/// 마지막 정리에서 쓰는 사각형 종류 (출처 문자열에서)
fn tidy_kind(src: &str) -> detect_seal::tidy::TidyKind {
    use detect_seal::tidy::TidyKind;
    match src.split(' ').next().unwrap_or("") {
        "서명란" => TidyKind::Sign,
        "필드" => TidyKind::Field,
        "잉크" => TidyKind::Ink,
        "빈" => TidyKind::Empty,
        "서명" => TidyKind::SignName,
        "전화" => TidyKind::PhoneCell,
        "줄" => TidyKind::Fill,
        _ => TidyKind::Det,
    }
}

/// 쪽 하나의 마스킹 단계 (탐지 결과 `dets`를 받아): 탐지 박스 → 사용자 입력 글(`terms`, 출처 "입력 {번호}") →
/// 서명란 → 필드·잉크 → 줄 메움·모양 정리 → 채우기. `serve` 화면은 탐지를 한 번만 하고 정책·입력 글이 바뀔 때
/// 이 단계만 다시 돈다
pub fn mask_page(
    pipe: &mut Pipeline,
    image: &RgbImage,
    text: OcrPage,
    dets: Vec<Detection>,
    timing: &crate::DetectTiming,
    terms: &[String],
    stats: &mut DiffStats,
) -> Result<PageRun, EvalError> {
    // 똑같이 나뉜 글자 박스를 글자 폭에 맞춰 다시 나눈다 (팩 [mask] tidy): 숫자 값의 시작이 키 글자 쪽으로 밀리지 않게
    let mut text = text;
    if pipe.pack.mask.is_some_and(|m| m.tidy) {
        mask::reweight_char_boxes(&mut text);
    }
    let pt = mask::page_text(&text);
    let mut times = PageTimes::default();
    times.0[PageTimes::RULES] = timing.rules;
    times.0[PageTimes::NER] = timing.ner;
    times.0[PageTimes::SLM] = timing.slm;
    let t = Instant::now();
    let mut sign_secs = 0.0;
    let mut vl_secs_page = 0.0;
    let mut fix_secs_page = 0.0;
    let mut rects = Vec::new();
    let mut rect_sources = Vec::new();
    let src_of = |d: &Detection| format!("탐지 {}/{:?}", crate::label_key(d.label), d.detector);
    if let Some(m) = &pipe.pack.mask {
        // 팩 [mask]: 줄 높이 전체 + 줄 높이 비율 여백, 이웃 줄에서 멈춤, 같은 줄 가까운 박스 합침
        let o = mask::BoxOptions {
            pad_x_h: m.pad_x_h,
            pad_y_h: m.pad_y_h,
            merge_gap_h: m.merge_gap_h,
            split_h: m.tilt_split_h,
        };
        for (di, r) in mask::detection_boxes(&pt, &text, &dets, &o) {
            rects.push(r);
            rect_sources.push(src_of(&dets[di]));
        }
    } else {
        for d in &dets {
            let rs = mask::detection_rects(&pt, std::slice::from_ref(d));
            rect_sources.extend(std::iter::repeat_n(src_of(d), rs.len()));
            rects.extend(rs);
        }
    }
    // 사용자 입력 글: 모든 줄에서 같은 글을 모두 찾아 글자 박스로 가림 (값은 기록하지 않고 번호만)
    for (ti, term) in terms.iter().enumerate() {
        for l in &text.lines {
            for (a, b) in find_term(&l.text, term) {
                let bs = l
                    .char_boxes
                    .get(a..=b.min(l.char_boxes.len().saturating_sub(1)));
                for s in ocr::segment_rects(bs.unwrap_or_default().iter().copied()) {
                    let sh = (s[3] - s[1]).max(4.0);
                    rects.push([
                        s[0] - 0.15 * sh,
                        s[1] - 0.1 * sh,
                        s[2] + 0.15 * sh,
                        s[3] + 0.1 * sh,
                    ]);
                    rect_sources.push(format!("입력 {ti}"));
                }
            }
        }
    }
    // OCR 오인식 보정 탐지 (--slm-fix, 비교 C1): 저신뢰 줄을 텍스트 SLM에 보내 틀린 글자 그대로의 span을 받고,
    // 그 줄 안에서 다시 찾아(못 찾으면 버림) OCR 글자 박스로 가린다. 원래 탐지는 그대로 (더하기만)
    if let Some((client, fo)) = &pipe.ocr_fix {
        let tf = Instant::now();
        let pchars: Vec<char> = pt.text.chars().collect();
        let mut covered = vec![false; pchars.len()];
        for d in &dets {
            for c in covered
                .iter_mut()
                .take(d.end.0.min(pchars.len()))
                .skip(d.start.0)
            {
                *c = true;
            }
        }
        // 줄마다: 탐지가 덮지 않은 숫자가 있나 (숫자가 모두 덮인 줄은 보내지 않음)
        let mut open_digit = vec![false; text.lines.len()];
        let mut has_digit = vec![false; text.lines.len()];
        for (k, ch) in pchars.iter().enumerate() {
            let Some(&li) = pt.line_of.get(k) else {
                continue;
            };
            if li < text.lines.len() && ch.is_ascii_digit() {
                has_digit[li] = true;
                open_digit[li] |= !covered[k];
            }
        }
        let mut cand: Vec<(f32, usize)> = text
            .lines
            .iter()
            .enumerate()
            .filter(|(i, l)| {
                (open_digit[*i] || !has_digit[*i])
                    && detect_slm::ocr_fix::is_candidate(
                        &l.text,
                        l.confidence,
                        fo.max_conf,
                        fo.min_digits,
                        fo.low_conf,
                    )
            })
            .map(|(i, l)| (l.confidence, i))
            .collect();
        cand.sort_by(|a, b| a.0.total_cmp(&b.0));
        cand.truncate(fo.max_lines);
        for (_, li) in cand {
            let l = &text.lines[li];
            let found = client.find(&l.text)?;
            stats.fix_calls += 1;
            let lchars: Vec<char> = l.text.chars().collect();
            for (label, span) in found {
                if !pipe.pack.masks(label) {
                    continue;
                }
                let hits = detect_slm::find_all(&lchars, &span);
                if hits.is_empty() {
                    stats.fix_dropped += 1;
                    continue;
                }
                stats.fix_spans += 1;
                for (a, b) in hits {
                    let bs = l.char_boxes.get(a..b.min(l.char_boxes.len()));
                    for r in ocr::segment_rects(bs.unwrap_or_default().iter().copied()) {
                        let h = (r[3] - r[1]).max(4.0);
                        rects.push([r[0] - fo.pad_h * h, r[1], r[2] + fo.pad_h * h, r[3]]);
                        rect_sources.push(format!("SLM보정 {}", label_key(label)));
                    }
                }
            }
        }
        let secs = tf.elapsed().as_secs_f64();
        stats.fix_secs += secs;
        times.0[PageTimes::SLM] += secs;
        fix_secs_page = secs;
    }
    let mut sign_rects = Vec::new();
    let ts = Instant::now();
    // 표의 세로 칸막이 선 (팩 [mask] cells): 짐작으로 잡는 값 자리가 옆 칸의 머리글을 덮지 않게 한다
    let grid = pipe
        .pack
        .mask
        .filter(|m| m.cells)
        .and_then(|_| detect_seal::ink::std_line_h(&text, 0.9))
        .map(|hh| detect_seal::grid::Grid::new(image, hh));
    let signs = detect_seal::detect_in(&text, Some(image), &pipe.pack.signature, grid.as_ref());
    // 짐작으로 잡은 칸 줄이기 (팩 [mask] tight): 서명란·빈 값·서명 줄 이름을 그 안에 실제로 적힌 범위로
    let tight = match (pipe.pack.mask.filter(|m| m.tight), &pipe.pack.ink) {
        (Some(m), Some(k)) => detect_seal::tight::Marks::new(image, &text, k, m.tight_contrast)
            .map(|marks| (marks, m.tight_pad_h)),
        _ => None,
    };
    for r in signs {
        if pipe.pack.masks_signature(&r.owner) {
            let rect = tight
                .as_ref()
                .map_or(r.rect, |(marks, pad)| marks.sign(r.rect, r.line, *pad));
            rects.push(rect);
            rect_sources.push("서명란".to_string());
            sign_rects.push(rect);
        }
    }
    // OCR이 못 읽은 서명 (팩 [signature] unread_ink): 날짜 줄 아래, 같은 행 왼쪽에 글이 있는 못 읽은 잉크.
    // 이미 찾은 서명란과 겹치면 더하지 않는다. 누구의 서명인지 모르므로 정책이 모르는 서명을 가릴 때만
    if let (true, Some(ink)) = (pipe.pack.signature.unread_ink, pipe.pack.ink.as_ref()) {
        if pipe.pack.masks_signature("unknown") {
            let pad = ink.pad_h * detect_seal::ink::std_line_h(&text, ink.printed_min_conf).unwrap_or(20.0);
            for r in detect_seal::unread::unread_signs(image, &text, ink) {
                let hit = |s: &[f32; 4]| s[0] < r[2] && r[0] < s[2] && s[1] < r[3] && r[1] < s[3];
                if sign_rects.iter().any(hit) {
                    continue;
                }
                let rect = [r[0] - pad, r[1] - pad, r[2] + pad, r[3] + pad];
                rects.push(rect);
                rect_sources.push("서명란".to_string());
                sign_rects.push(rect);
            }
        }
    }
    sign_secs += ts.elapsed().as_secs_f64();
    // 필드 영역: 개인정보 양식 키의 값 칸 전체 (ISSUE-002·003). 값 칸 라벨로 마스킹 정책을 따르고,
    // 출처에 라벨을 붙여 오탐을 라벨별로 센다 (예: "필드 NAME")
    // 필드 영역을 좁게 (팩 [fields] strict): 탐지가 이미 덮은 글자는 빼고 남은 글자만 가린다
    let mut det_cover = vec![false; pt.boxes.len()];
    for d in &dets {
        for c in det_cover
            .iter_mut()
            .take(d.end.0.min(pt.boxes.len()))
            .skip(d.start.0)
        {
            *c = true;
        }
    }
    let not_name = |s: &str| pipe.pack.is_not_a_key_name(s, None);
    let covered =
        |li: usize, ci: usize| pt.pos(li, ci).and_then(|p| det_cover.get(p)) == Some(&true);
    let field_opts = detect_seal::FieldOptions {
        not_name: &not_name,
        covered: &covered,
        boxes_only: false,
    };
    let box_opts = detect_seal::FieldOptions {
        not_name: &not_name,
        covered: &covered,
        boxes_only: true,
    };
    for (src, rs) in [
        (
            "필드",
            detect_seal::field_regions_opts(
                &text,
                &pipe.pack.fields.keys,
                pipe.pack.mask.map_or(0.0, |m| m.tilt_split_h),
                grid.as_ref(),
                pipe.pack.fields.strict.then_some(&field_opts),
            ),
        ),
        (
            // 글자칸 전용 키 (팩 [fields] box_keys): 키 옆 네모 글자칸 줄의 글자만
            "필드",
            if pipe.pack.fields.box_keys.is_empty() {
                Vec::new()
            } else {
                detect_seal::field_regions_opts(
                    &text,
                    &pipe.pack.fields.box_keys,
                    0.0,
                    grid.as_ref(),
                    Some(&box_opts),
                )
            },
        ),
        (
            // 열 머리글이 생년월일인 표의 날짜 칸 (팩 [fields] column_dates)
            "필드",
            if pipe.pack.fields.column_dates {
                crate::column::birth_dates(
                    &text,
                    &pipe.pack.fields.keys,
                    detect_rules::date::today_kst(),
                )
            } else {
                Vec::new()
            },
        ),
        (
            "빈 값",
            detect_seal::empty_value_regions_in(&text, &pipe.pack.signature, grid.as_ref()),
        ),
        (
            "서명 줄 이름",
            detect_seal::sign_name_regions_in(&text, &pipe.pack.signature, grid.as_ref()),
        ),
    ] {
        for r in rs.into_iter().filter(|r| pipe.pack.masks(r.label)) {
            // 빈 값 칸은 적힌 것이 없으면 가리지 않고, 서명 줄 이름 칸은 적힌 범위로 줄인다. 필드 영역은 OCR 글자 박스라 그대로
            let rect = match (&tight, src) {
                (Some((marks, pad)), "빈 값") => marks.value(r.rect, *pad),
                (Some((marks, pad)), "서명 줄 이름") => Some(marks.sign_auto(r.rect, *pad)),
                _ => Some(r.rect),
            };
            let Some(rect) = rect else { continue };
            rects.push(rect);
            rect_sources.push(format!("{src} {}", crate::label_key(r.label)));
        }
    }
    // 손글씨 잉크 (팩 [ink]): OCR이 못 읽은 손글씨 값을 잉크 덩어리로 — 필드 키 값 자리에 있으면 더함 (빼지 않음)
    // 손글씨 "전화" 칸 (팩 [ink_phone]): 휴대전화·못 읽음은 가리고 확신 있는 유선·대표번호는 둠
    if let Some(k) = &pipe.pack.ink {
        // 값을 찾은 칸 판정용: 규칙·NER·SLM 탐지 사각형
        let found: Vec<[f32; 4]> = rects
            .iter()
            .zip(&rect_sources)
            .filter(|(_, s)| s.starts_with("탐지 "))
            .map(|(r, _)| *r)
            .collect();
        let (ink, phone) = detect_seal::ink::ink_and_phone_regions_in(
            image,
            &text,
            &pipe.pack.fields.keys,
            k,
            pipe.pack.ink_phone.as_ref(),
            &found,
            grid.as_ref(),
        );
        for (src, rs) in [("잉크", ink), ("전화 칸", phone)] {
            for r in rs.into_iter().filter(|r| pipe.pack.masks(r.label)) {
                rects.push(r.rect);
                rect_sources.push(format!("{src} {}", crate::label_key(r.label)));
            }
        }
    }
    // PaddleOCR-VL 줄 재읽기 (--vl, 팩 [vl]): 대상 줄을 VL로 다시 읽어 그 글에서 탐지가 나오면 줄 단위로 더함.
    // 원래 OCR 탐지·사각형은 그대로 (더하기만). 같은 값이 다른 OCR 줄에 있으면 그 글자도 가림
    if let (Some(v), true) = (pipe.pack.vl, pipe.vl.is_some()) {
        let tv = Instant::now();
        let regions: Vec<[f32; 4]> = rects
            .iter()
            .zip(&rect_sources)
            .filter(|(_, s)| {
                s.starts_with("필드 ") || s.starts_with("잉크 ") || s.starts_with("빈 값 ")
            })
            .map(|(r, _)| *r)
            .collect();
        let targets = vl_targets(image, &text, &regions, &v);
        let hh = detect_seal::ink::std_line_h(&text, 0.9).unwrap_or(20.0);
        let mut reads = Vec::new();
        if let Some(client) = &pipe.vl {
            for &li in &targets {
                let Some(mut crop) = ocr::prep::quad_crop(image, &text.lines[li].poly) else {
                    continue;
                };
                // OCR 입력과 같은 전처리 (빨간색 약화 — 지금 설정)
                ocr::prep::suppress_red(&mut crop);
                let mut png = Vec::new();
                crop.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .map_err(|e| EvalError::Other(format!("VL 줄 이미지 인코딩 실패: {e}")))?;
                reads.push((li, client.read(&png)?));
                stats.vl_calls += 1;
            }
        }
        let min_prop = pipe.pack.policy.propagate_min_chars.max(3);
        for (li, vt) in reads {
            let (vd, _) = pipe.detect(&vt, crate::TextKind::OcrLines)?;
            let Some(first) = vd.first() else {
                continue;
            };
            let r = bbox(&text.lines[li].poly);
            let p = v.pad_h * hh;
            rects.push([r[0] - p, r[1] - p, r[2] + p, r[3] + p]);
            rect_sources.push(format!("VL {}", label_key(first.label)));
            if !v.propagate {
                continue;
            }
            let chars: Vec<char> = vt.chars().collect();
            for d in &vd {
                let val: Vec<char> = chars[d.start.0.min(chars.len())..d.end.0.min(chars.len())]
                    .iter()
                    .filter(|c| !c.is_whitespace())
                    .copied()
                    .collect();
                if val.len() < min_prop {
                    continue;
                }
                for (lj, l) in text.lines.iter().enumerate() {
                    if lj == li {
                        continue;
                    }
                    for (a, b) in find_flat(&l.text, &val) {
                        let bs = l
                            .char_boxes
                            .get(a..=b.min(l.char_boxes.len().saturating_sub(1)));
                        for s in ocr::segment_rects(bs.unwrap_or_default().iter().copied()) {
                            let sh = (s[3] - s[1]).max(4.0);
                            rects.push([s[0] - 0.3 * sh, s[1], s[2] + 0.3 * sh, s[3]]);
                            rect_sources.push(format!("VL 전파 {}", label_key(d.label)));
                        }
                    }
                }
            }
        }
        let secs = tv.elapsed().as_secs_f64();
        stats.vl_secs += secs;
        times.0[PageTimes::VL] = secs;
        vl_secs_page = secs;
    }
    // 번호만 가리는 라벨 (팩 [fields] number_only): 번호 앞의 글(은행 이름)을 덮은 짐작 사각형을 번호에서 자른다
    if !pipe.pack.fields.number_only.is_empty() {
        let labels: Vec<String> = pipe.pack.fields.number_only.iter().map(|l| label_key(*l)).collect();
        cut_before_number(&mut rects, &rect_sources, &labels);
    }
    // 구멍 메우기 (팩 [mask] fill_line): 같은 OCR 줄의 사각형(서명란 제외) x 범위를 줄 높이로 하나로
    if let Some(m) = pipe.pack.mask.filter(|m| m.fill_line) {
        let line_rects: Vec<[f32; 4]> = rects
            .iter()
            .zip(&rect_sources)
            .filter(|(_, s)| s.as_str() != "서명란")
            .map(|(r, _)| *r)
            .collect();
        // 잡음 줄(대각선 워터마크 등 — 높이가 표준 줄 높이 × fill_max_line_h 넘는 줄)은 줄 메움에서 뺀다
        let max_line_h = m.fill_max_line_h * mask::shape::page_geometry(&text).1;
        // 같은 값끼리만 (팩 fill_same_value): 출처가 같은 사각형끼리 묶어 따로 메운다 — 다른 값의 사각형을 이으면
        // 그 사이의 사업주 전화·법조문까지 덮는다
        let groups: Vec<Vec<[f32; 4]>> = if m.fill_same_value {
            let mut by: BTreeMap<&str, Vec<[f32; 4]>> = BTreeMap::new();
            for (r, s) in rects.iter().zip(&rect_sources) {
                if s.as_str() != "서명란" {
                    by.entry(s.as_str()).or_default().push(*r);
                }
            }
            by.into_values().filter(|g| g.len() >= 2).collect()
        } else {
            vec![line_rects]
        };
        let min_join = if m.fill_same_value { 2 } else { 1 };
        for g in groups {
            for r in
                mask::line_fill_joined(&text, &g, m.fill_gap_h, m.tilt_split_h, max_line_h, min_join)
            {
                rects.push(r);
                rect_sources.push("줄 메움".to_string());
            }
        }
    }
    // 마스킹 박스 규격 맞추기 (팩 [mask] fit): 쪽마다 잉크로 뽑은 규격 높이 단계에 모든 사각형을 맞춘다.
    // 붙어 있는 사각형은 한 묶음으로 같은 높이가 되어 직사각형 하나로 보인다
    if let (Some(m), Some((marks, _))) = (pipe.pack.mask.filter(|m| m.fit), &tight) {
        let kinds: Vec<_> = rect_sources.iter().map(|s| box_kind(s)).collect();
        let o = detect_seal::fit::FitOptions {
            pad_g: m.fit_pad,
            step_g: m.fit_step,
            tail_g: m.fit_tail,
        };
        rects = marks.fit(&rects, &kinds, &o);
        sign_rects = rects
            .iter()
            .zip(&rect_sources)
            .filter(|(_, s)| s.as_str() == "서명란")
            .map(|(r, _)| *r)
            .collect();
    }
    // 마지막 정리 (팩 [mask] tidy): 겹친 사각형을 하나로, 좌우 끝을 글자 사이 빈틈에, 가는 조각·빈 사각형은 버림
    if let (Some(_), Some((marks, _))) = (pipe.pack.mask.filter(|m| m.tidy), &tight) {
        let kinds: Vec<_> = rect_sources.iter().map(|s| tidy_kind(s)).collect();
        // 칸 이름과 붙어 읽힌 값 (팩 [mask] joints): 규칙 탐지가 같은 OCR 줄의 탐지되지 않은 글자 바로 뒤에서 시작하는 자리.
        // - 앞 글자가 문장 부호·숫자면 뺀다: 덮여도 되는 글자이고, 여백을 줄이면 "월급:2,530,000"이 덜 가려진다
        // - NER 탐지는 값 앞의 글이 팩에 적힌 칸 이름으로 끝날 때만 넣는다: 이름 중간부터 잡는 일이 있어 앞 글자가
        //   값일 수 있다 ("대표이사이민준"에서 "민준"만 — 앞의 글 "대표이사이"는 칸 이름으로 끝나지 않는다)
        let joints: Vec<detect_seal::joint::Joint> = if pipe.pack.mask.is_some_and(|m| m.joints) {
            let pc: Vec<char> = pt.text.chars().collect();
            dets.iter()
                .filter_map(|d| {
                    let s = d.start.0;
                    let k = s.checked_sub(1)?;
                    if pt.line_of.get(k)? != pt.line_of.get(s)?
                        || !pc.get(k)?.is_alphabetic()
                        || det_cover[k]
                    {
                        return None;
                    }
                    // 칸 이름이 같은 OCR 줄에서 시작하는 x (칸 이름의 앞쪽이 다른 줄이면 이 줄에 있는 첫 글자)
                    let key_x = pipe.pack.key_start(&pc, s).and_then(|a| {
                        (a..s)
                            .filter(|&i| pt.line_of.get(i) == pt.line_of.get(s))
                            .find_map(|i| *pt.boxes.get(i)?)
                            .map(|b| b[0])
                    });
                    if d.detector != pii_core::Detector::Rule && key_x.is_none() {
                        return None;
                    }
                    let (b, p) = ((*pt.boxes.get(s)?)?, (*pt.boxes.get(k)?)?);
                    Some(detect_seal::joint::Joint { x: b[0], prev_x: p[0], y0: b[1], y1: b[3], key_x })
                })
                .collect()
        } else {
            Vec::new()
        };
        let tidied = marks.tidy_at(&rects, &kinds, &joints);
        rect_sources = tidied
            .iter()
            .map(|(i, _)| rect_sources[*i].clone())
            .collect();
        rects = tidied.into_iter().map(|(_, r)| r).collect();
        sign_rects = rects
            .iter()
            .zip(&rect_sources)
            .filter(|(_, s)| s.as_str() == "서명란")
            .map(|(r, _)| *r)
            .collect();
    }
    // 마스크 모양 정리 (팩 [mask] shape): 서명란은 그대로, 나머지는 표 칸·높이 통일·같은 줄 합치기 (원래 영역 포함)
    if let Some(m) = pipe.pack.mask.filter(|m| m.shape) {
        let o = mask::shape::ShapeOptions {
            table_cells: m.table_cells,
            cell_max_h: m.cell_max_h,
            line_h: m.line_h,
            big_ratio: m.big_ratio,
            big_h: m.big_h,
            pad_h: m.shape_pad_h,
            gap_h: m.shape_gap_h,
        };
        let (sign, rest): (Vec<_>, Vec<_>) = rects
            .iter()
            .copied()
            .zip(rect_sources.iter().cloned())
            .partition(|(_, s)| s.as_str() == "서명란");
        let rest_rects: Vec<[f32; 4]> = rest.iter().map(|x| x.0).collect();
        let shaped = mask::shape::normalize_rects(image, &text, &rest_rects, &o);
        rects = sign.iter().map(|x| x.0).collect();
        rect_sources = sign.into_iter().map(|x| x.1).collect();
        for (i, r) in shaped {
            rects.push(r);
            rect_sources.push(rest[i].1.clone());
        }
    }
    let mut masked = image.clone();
    mask::fill(&mut masked, &rects);
    let all = t.elapsed().as_secs_f64();
    stats.mask_secs += all;
    times.0[PageTimes::SIGN] = sign_secs;
    times.0[PageTimes::MASK] = (all - sign_secs - vl_secs_page - fix_secs_page).max(0.0);
    Ok(PageRun {
        masked,
        rects,
        text,
        page_text: pt.text,
        detections: dets,
        sign_rects,
        rect_sources,
        times,
    })
}

/// VLM 줄 출력 정리: 앞뒤 공백·코드 울타리·따옴표를 떼고 줄바꿈·연속 공백은 공백 하나로
pub fn clean_vlm_line(s: &str) -> String {
    let t = s
        .trim()
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '\u{201C}' | '\u{201D}'));
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 새 글(`new`)의 글자마다 박스. 옛 글(`old`, 글자 박스 `boxes`)과 편집 거리로 정렬해 같거나 바뀐 글자는 옛 박스를
/// 그대로, 끼어든 글자는 앞뒤 박스 사이를 고르게 나눈 박스를 받는다 (사이가 없으면 앞뒤 박스를 합친 범위).
/// 옛 글자 박스가 없으면 줄 박스 `line`을 글자 수로 나눈다
pub fn align_char_boxes(
    old: &[char],
    boxes: &[[f32; 4]],
    new: &[char],
    line: [f32; 4],
) -> Vec<[f32; 4]> {
    let m = new.len();
    let n = old.len().min(boxes.len());
    if m == 0 {
        return Vec::new();
    }
    if n == 0 {
        let w = (line[2] - line[0]) / m as f32;
        return (0..m)
            .map(|k| {
                let x = line[0] + w * k as f32;
                [x, line[1], x + w, line[3]]
            })
            .collect();
    }
    let old = &old[..n];
    // 편집 거리 표 (줄 하나라 크기 작음)
    let mut d = vec![vec![0u32; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i as u32;
    }
    for (j, c) in d[0].iter_mut().enumerate() {
        *c = j as u32;
    }
    for i in 1..=n {
        for j in 1..=m {
            let sub = d[i - 1][j - 1] + u32::from(old[i - 1] != new[j - 1]);
            d[i][j] = sub.min(d[i - 1][j] + 1).min(d[i][j - 1] + 1);
        }
    }
    // 되짚기: 새 글자 j → 옛 글자 i
    let mut map: Vec<Option<usize>> = vec![None; m];
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        if d[i][j] == d[i - 1][j - 1] + u32::from(old[i - 1] != new[j - 1]) {
            map[j - 1] = Some(i - 1);
            i -= 1;
            j -= 1;
        } else if d[i][j] == d[i - 1][j] + 1 {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    let mut out = vec![[0.0f32; 4]; m];
    let mut j = 0;
    while j < m {
        if let Some(i) = map[j] {
            out[j] = boxes[i];
            j += 1;
            continue;
        }
        let s = j;
        while j < m && map[j].is_none() {
            j += 1;
        }
        let prev = s.checked_sub(1).and_then(|k| map[k]).map(|i| boxes[i]);
        let next = map.get(j).copied().flatten().map(|i| boxes[i]);
        let mut x0 = prev.map_or(line[0], |b| b[2]);
        let mut x1 = next.map_or(line[2], |b| b[0]);
        if x1 - x0 < 1.0 {
            x0 = prev.map_or(x0.min(x1), |b| b[0]);
            x1 = next.map_or(x0.max(x1), |b| b[2]);
        }
        let ys: Vec<[f32; 4]> = prev.into_iter().chain(next).collect();
        let (y0, y1) = if ys.is_empty() {
            (line[1], line[3])
        } else {
            (
                ys.iter().map(|b| b[1]).fold(f32::MAX, f32::min),
                ys.iter().map(|b| b[3]).fold(f32::MIN, f32::max),
            )
        };
        let w = (x1 - x0) / (j - s) as f32;
        for (k, o) in out[s..j].iter_mut().enumerate() {
            let x = x0 + w * k as f32;
            *o = [x, y0, x + w, y1];
        }
    }
    out
}

/// VLM 줄 읽기 (`--vlm-read`, 비교 D — OCR 상자 + VLM 읽기): OCR이 검출한 줄마다 잘라(OCR 입력과 같은 빨간색 약화)
/// VLM이 읽은 글로 줄 글을 바꾼다. 글자 박스는 [`align_char_boxes`]로 OCR 글자 박스를 물려받고, 신뢰도는 OCR 값을
/// 둔다. 출력이 비었거나 OCR 글의 2배 + 10자보다 길면(지어냄 의심) OCR 글을 둔다. 바뀌기 전 줄은 `replaced`에 남겨
/// 서명란 앵커를 양쪽에서 찾게 한다 (재인식과 같은 규칙). `pipe.vlm_read_below`가 0보다 크면 OCR 신뢰도가 그보다
/// 낮은 줄만 보낸다 (저신뢰 줄만 읽기). 반환 = 걸린 시간(초)
pub fn vlm_read_page(
    pipe: &Pipeline,
    image: &RgbImage,
    text: &mut OcrPage,
    stats: &mut DiffStats,
) -> Result<f64, EvalError> {
    let Some(client) = &pipe.vlm_read else {
        return Ok(0.0);
    };
    let t = Instant::now();
    for li in 0..text.lines.len() {
        if pipe.vlm_read_below > 0.0 && text.lines[li].confidence >= pipe.vlm_read_below {
            stats.vread_skipped += 1;
            continue;
        }
        let Some(mut crop) = ocr::prep::quad_crop(image, &text.lines[li].poly) else {
            continue;
        };
        ocr::prep::suppress_red(&mut crop);
        let mut png = Vec::new();
        crop.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|e| EvalError::Other(format!("VLM 줄 이미지 인코딩 실패: {e}")))?;
        let got = clean_vlm_line(&client.read(&png)?);
        stats.vread_calls += 1;
        let l = &text.lines[li];
        let old: Vec<char> = l.text.chars().collect();
        let new: Vec<char> = got.chars().collect();
        if new.is_empty() || new.len() > 2 * old.len() + 10 {
            stats.vread_kept += 1;
            continue;
        }
        if new == old {
            continue;
        }
        let boxes = align_char_boxes(&old, &l.char_boxes, &new, bbox(&l.poly));
        let orig = l.clone();
        let l = &mut text.lines[li];
        l.text = got;
        l.char_boxes = boxes;
        text.replaced.push(orig);
        stats.vread_changed += 1;
    }
    let secs = t.elapsed().as_secs_f64();
    stats.vread_secs += secs;
    Ok(secs)
}

/// VLM 직접 추출 (`--vlm-direct`, 비교 B): OCR 없이 쪽 이미지를 줄여 VLM에 보내고, 받은 상자(0~1000)를 원본
/// 좌표로 바꿔 가린다. 규칙·NER·서명란·필드 영역·잉크 찾기는 쓰지 않는다 (VLM 혼자의 성능). 정책상 끈 라벨은
/// 가리지 않고, 모르는 라벨·서명은 가린다 (유출 방지 우선 — 서명은 소속을 모르므로)
pub fn process_page_vlm(
    pipe: &Pipeline,
    image: &RgbImage,
    stats: &mut DiffStats,
) -> Result<PageRun, EvalError> {
    let Some((client, vo)) = &pipe.vlm else {
        return Err(EvalError::Other(
            "VLM 직접 추출 클라이언트가 없습니다".into(),
        ));
    };
    let t = Instant::now();
    let (w, h) = image.dimensions();
    let s = (vo.long_side as f32 / w.max(h) as f32).min(1.0);
    let small = if s < 1.0 {
        image::imageops::resize(
            image,
            ((w as f32 * s).round() as u32).max(1),
            ((h as f32 * s).round() as u32).max(1),
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        image.clone()
    };
    let mut png = Vec::new();
    small
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| EvalError::Other(format!("VLM 쪽 이미지 인코딩 실패: {e}")))?;
    let page = client.extract(&png)?;
    stats.vlm_calls += 1;
    stats.vlm_items += page.items.len();
    let mut rects = Vec::new();
    let mut rect_sources = Vec::new();
    let mut sign_rects = Vec::new();
    for it in page.items {
        let sign = matches!(
            it.label,
            Some(Label::Signature | Label::Seal | Label::Fingerprint)
        );
        if let Some(l) = it.label
            && !sign
            && !pipe.pack.masks(l)
        {
            continue;
        }
        let p = vo.pad_px;
        let r = [
            it.bbox[0] / 1000.0 * w as f32 - p,
            it.bbox[1] / 1000.0 * h as f32 - p,
            it.bbox[2] / 1000.0 * w as f32 + p,
            it.bbox[3] / 1000.0 * h as f32 + p,
        ];
        rects.push(r);
        if sign {
            rect_sources.push("서명란".to_string());
            sign_rects.push(r);
        } else {
            rect_sources.push(format!(
                "VLM {}",
                it.label.map_or_else(|| "?".to_string(), label_key)
            ));
        }
    }
    let mut masked = image.clone();
    mask::fill(&mut masked, &rects);
    let secs = t.elapsed().as_secs_f64();
    stats.vlm_secs += secs;
    stats.detect_secs += secs;
    let mut times = PageTimes::default();
    times.0[PageTimes::SLM] = secs;
    Ok(PageRun {
        masked,
        rects,
        text: OcrPage {
            width: w,
            height: h,
            ..OcrPage::default()
        },
        page_text: String::new(),
        detections: Vec::new(),
        sign_rects,
        rect_sources,
        times,
    })
}

/// 채점 대상 span 하나의 결과
#[derive(Debug, Clone)]
pub struct SpanOutcome {
    pub span_id: u32,
    pub label: Label,
    /// OCR(또는 PDF 텍스트)에 값이 온전히 나왔나
    pub in_text: bool,
    /// 유출이면 실패 유형
    pub failure: Option<&'static str>,
}

/// 채점 대상인가 (정책상 가리는 라벨, 이미지 전용 라벨 제외)
pub fn scored_label(pack: &rulepack::RulePack, l: Label) -> bool {
    pack.masks(l) && !l.is_image_only()
}

/// 마스크 사각형 출처의 라벨 ("탐지 SALARY/Rule" → SALARY, "필드 NAME" → NAME). 줄 메움·서명란은 라벨 없음
pub fn rect_label(src: &str) -> Option<&str> {
    if src == "줄 메움" || src == "서명란" {
        return None;
    }
    if let Some(rest) = src.strip_prefix("탐지 ") {
        return rest.split('/').next();
    }
    src.split_whitespace().last()
}

/// 이 쪽에 박스가 있는 채점 대상 span마다 유출 여부·실패 유형
pub fn span_outcomes(
    label: &DocLabel,
    page_no: u32,
    run: &PageRun,
    pack: &rulepack::RulePack,
) -> Vec<SpanOutcome> {
    let boxes: Vec<&BoxLabel> = label.boxes.iter().filter(|b| b.page == page_no).collect();
    let text_flat = flat(&run.page_text);
    let ocr_rects: Vec<[f32; 4]> = run
        .text
        .lines
        .iter()
        .flat_map(|l| l.char_boxes.iter().copied())
        .collect();
    let mut out = Vec::new();
    for s in &label.spans {
        if !scored_label(pack, s.label) {
            continue;
        }
        let sb: Vec<&&BoxLabel> = boxes.iter().filter(|b| b.span_id == Some(s.id)).collect();
        if sb.is_empty() {
            continue;
        }
        let value = flat(&s.value);
        let in_text = !value.is_empty() && text_flat.contains(&value);
        let leaked = sb.iter().any(|b| quad_coverage(&b.poly, &run.rects) < 0.9);
        let failure = leaked.then(|| {
            // 부분 가림 = 이 값과 같은 라벨의 사각형이 일부를 덮음. 옆 값·줄 메움·서명란 사각형에 우연히 걸린 것은
            // 이 값의 탐지 누락으로 본다 (2026-11-15 사용자 결정 — 예전에는 아무 사각형이나 5% 넘으면 부분 가림)
            let key = label_key(s.label);
            let same: Vec<[f32; 4]> = run
                .rects
                .iter()
                .zip(&run.rect_sources)
                .filter(|(_, src)| rect_label(src) == Some(key.as_str()))
                .map(|(r, _)| *r)
                .collect();
            let partial = sb.iter().any(|b| quad_coverage(&b.poly, &same) > 0.05);
            if partial {
                "박스 부분 가림 (매핑·경계)"
            } else if !in_text {
                let seen = sb
                    .iter()
                    .any(|b| ocr_rects.iter().any(|r| intersects(*r, bbox(&b.poly))));
                if seen {
                    "OCR 오인식"
                } else {
                    "OCR 미검출"
                }
            } else if crate::SENSITIVE.contains(&s.label) {
                let line = run
                    .page_text
                    .lines()
                    .find(|l| flat(l).contains(&value))
                    .unwrap_or("");
                if detect_slm::is_triggered(line, &pack.slm.triggers, &pack.slm.trigger_exclude) {
                    "SLM 탐지 누락"
                } else {
                    "SLM 트리거 누락"
                }
            } else {
                "규칙·NER 탐지 누락"
            }
        });
        out.push(SpanOutcome {
            span_id: s.id,
            label: s.label,
            in_text,
            failure,
        });
    }
    out
}

/// 박스 부분 가림 사례의 모양 (원인 분류용)
fn partial_info(sb: &[&&BoxLabel], run: &PageRun) -> PartialInfo {
    let covs: Vec<f64> = sb
        .iter()
        .map(|b| quad_coverage(&b.poly, &run.rects))
        .collect();
    let mut info = PartialInfo {
        boxes: sb.len(),
        boxes_full: covs.iter().filter(|c| **c >= 0.9).count(),
        min_cov: covs.iter().copied().fold(1.0, f64::min),
        ..PartialInfo::default()
    };
    let lines: Vec<([f32; 4], f32)> = run
        .text
        .lines
        .iter()
        .map(|l| (bbox(&l.poly), l.confidence))
        .collect();
    let (mut n, mut in_ocr, mut sx, mut sy) = (0usize, 0usize, 0.0f64, 0.0f64);
    let mut hs = Vec::new();
    for b in sb {
        let bb = bbox(&b.poly);
        let (bw, bh) = ((bb[2] - bb[0]).max(1.0), (bb[3] - bb[1]).max(1.0));
        let step = (bw.min(bh) / 8.0).clamp(0.5, 4.0);
        let mut y = bb[1] + step / 2.0;
        while y < bb[3] {
            let mut x = bb[0] + step / 2.0;
            while x < bb[2] {
                let covered = run
                    .rects
                    .iter()
                    .any(|r| r[0] <= x && x <= r[2] && r[1] <= y && y <= r[3]);
                if in_quad(&b.poly, x, y) && !covered {
                    n += 1;
                    in_ocr += usize::from(
                        lines
                            .iter()
                            .any(|(r, _)| r[0] <= x && x <= r[2] && r[1] <= y && y <= r[3]),
                    );
                    sx += f64::from((x - bb[0]) / bw);
                    sy += f64::from((y - bb[1]) / bh);
                }
                x += step;
            }
            y += step;
        }
        for (r, c) in &lines {
            if intersects(*r, bb) {
                hs.push(f64::from(bh / (r[3] - r[1]).max(1.0)));
                info.ocr_conf = Some(info.ocr_conf.map_or(*c, |m: f32| m.min(*c)));
            }
        }
        info.sign_overlap |= run.sign_rects.iter().any(|r| intersects(*r, bb));
        for (r, s) in run.rects.iter().zip(&run.rect_sources) {
            if intersects(*r, bb) && !info.srcs.contains(s) {
                info.srcs.push(s.clone());
            }
        }
    }
    if n > 0 {
        info.uncov_in_ocr = in_ocr as f64 / n as f64;
        info.uncov_x = sx / n as f64;
        info.uncov_y = sy / n as f64;
    }
    if !hs.is_empty() {
        hs.sort_by(f64::total_cmp);
        info.h_ratio = hs[hs.len() / 2];
    }
    info
}

/// 쪽 하나 채점
pub fn score_page(
    label: &DocLabel,
    page_no: u32,
    run: &PageRun,
    pack: &rulepack::RulePack,
    stats: &mut DiffStats,
) {
    let boxes: Vec<&BoxLabel> = label.boxes.iter().filter(|b| b.page == page_no).collect();
    // 박스 높이 편차 (서명란 제외)
    let hs: Vec<f64> = run
        .rects
        .iter()
        .zip(&run.rect_sources)
        .filter(|(_, s)| s.as_str() != "서명란")
        .map(|(r, _)| f64::from(r[3] - r[1]))
        .collect();
    if !hs.is_empty() {
        let m = hs.iter().sum::<f64>() / hs.len() as f64;
        let var = hs.iter().map(|h| (h - m).powi(2)).sum::<f64>() / hs.len() as f64;
        stats.box_h_std.push(var.sqrt());
    }
    // span: 이 쪽에 박스가 있는 것
    for o in span_outcomes(label, page_no, run, pack) {
        stats.spans += 1;
        stats.value_in_text += usize::from(o.in_text);
        let e = stats.by_label.entry(crate::label_key(o.label)).or_default();
        e.1 += 1;
        if let Some(kind) = o.failure {
            e.0 += 1;
            stats.leaked += 1;
            *stats.failures.entry(kind.to_string()).or_default() += 1;
            let span = label.spans.iter().find(|s| s.id == o.span_id);
            // 사각형이 조금이라도 덮은 유출이면 모양을 남김 (부분 가림·탐지 누락 원인 분류용)
            let sb: Vec<&&BoxLabel> = boxes
                .iter()
                .filter(|b| b.span_id == Some(o.span_id))
                .collect();
            let partial = sb
                .iter()
                .any(|b| quad_coverage(&b.poly, &run.rects) > 0.05)
                .then(|| partial_info(&sb, run));
            stats.cases.push(CaseRow {
                doc: label.doc_id.clone(),
                page: page_no + 1,
                kind: "유출".into(),
                id: o.span_id,
                label: crate::label_key(o.label),
                detail: kind.into(),
                hand: span.is_some_and(|s| s.hand),
                partial,
            });
        }
    }
    // PII 값 CER (채점 대상 span과 같은 범위)
    for r in crate::ocr_quality::read_values(label, page_no, &run.text, |l| scored_label(pack, l)) {
        stats.cer.0 += r.edits();
        stats.cer.1 += r.chars();
        if r.hand {
            stats.cer_hand.0 += r.edits();
            stats.cer_hand.1 += r.chars();
        }
    }
    // 서명란 표시
    for b in boxes.iter().filter(|b| b.kind.is_some()) {
        let cov = quad_coverage(&b.poly, &run.rects);
        let owner = b
            .owner
            .map_or("unknown".to_string(), |o| format!("{o:?}").to_lowercase());
        if pack.masks_signature(&owner) {
            stats.sign_boxes += 1;
            stats.sign_covered += usize::from(cov >= 0.9);
            if cov < 0.9 {
                // 앵커 미검출(이 자리 근처에 서명란 영역 없음) / 영역 어긋남(있는데 덜 덮음)
                let bb = bbox(&b.poly);
                let h = (bb[3] - bb[1]).max(8.0);
                let near = [bb[0] - h, bb[1] - h, bb[2] + h, bb[3] + h];
                let kind = if run.sign_rects.iter().any(|r| intersects(*r, near)) {
                    "서명란 영역 어긋남"
                } else {
                    "서명란 앵커 미검출"
                };
                *stats.failures.entry(kind.into()).or_default() += 1;
            }
        } else {
            stats.employer_sign_boxes += 1;
            stats.employer_sign_masked += usize::from(cov >= 0.5);
        }
    }
    // 하드네거티브
    for b in boxes.iter().filter(|b| b.negative_id.is_some()) {
        stats.negatives += 1;
        let hit = quad_coverage(&b.poly, &run.rects) >= 0.5;
        stats.negatives_masked += usize::from(hit);
        if hit {
            // 오탐 종류 (하드네거티브 source 접미사, 값 없음)
            let kind = label
                .negatives
                .iter()
                .find(|n| Some(n.id) == b.negative_id)
                .map_or("?".to_string(), |n| crate::negative_kind(&n.source));
            *stats.failures.entry(format!("오탐 {kind}")).or_default() += 1;
            // 어느 영역이 덮었나 (가장 많이 덮은 출처)
            let src = run
                .rects
                .iter()
                .zip(&run.rect_sources)
                .map(|(r, s)| (quad_coverage(&b.poly, std::slice::from_ref(r)), s.as_str()))
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map_or("?", |x| x.1);
            *stats.failures.entry(format!("오탐:{src}")).or_default() += 1;
            stats.cases.push(CaseRow {
                doc: label.doc_id.clone(),
                page: page_no + 1,
                kind: "오탐".into(),
                id: b.negative_id.unwrap_or_default(),
                label: kind,
                detail: src.to_string(),
                hand: false,
                partial: None,
            });
        }
    }
}

/// 이미지 파일 → OCR 쪽 (시간 기록)
/// 이미지 파일 → OCR 쪽 + 단계 시간 (전처리 = 파일 읽기·디코드 + OCR 입력 전처리, 검출 = 측정용 검출기 시간,
/// 인식 = OCR 한 번 − 검출, 재인식). 두 번째 값은 측정용 검출 시간 — 쪽 처리 시간에서 빼야 한다
pub fn ocr_image(
    engine: &OcrEngine,
    path: &Path,
    stats: &mut DiffStats,
) -> Result<(RgbImage, OcrPage, PageTimes, f64), EvalError> {
    let t0 = Instant::now();
    let bytes =
        std::fs::read(path).map_err(|e| EvalError::Other(format!("{}: {e}", path.display())))?;
    let img = image::load_from_memory(&bytes)
        .map_err(|e| EvalError::Other(format!("{}: {e}", path.display())))?
        .to_rgb8();
    let read = t0.elapsed().as_secs_f64();
    let t = Instant::now();
    // OCR 입력만 전처리 (엔진 설정) — 돌려주는 이미지는 원본 (마스킹·도장 탐지용)
    let page = engine.recognize_dpi(img.clone(), ocr::prep::file_dpi(&bytes))?;
    let o = engine.last_times();
    stats.extract_secs += t.elapsed().as_secs_f64() - o.det_probe;
    let mut times = PageTimes::default();
    times.0[PageTimes::PRE] = read + o.prep;
    times.0[PageTimes::DET] = o.det_probe;
    times.0[PageTimes::REC] = (o.ocr - o.det_probe).max(0.0);
    times.0[PageTimes::REREAD] = o.reread;
    Ok((img, page, times, o.det_probe))
}

/// 라벨이 Label 하나라도 정책상 가리는가 (리포트용)
pub fn masked_label(pack: &rulepack::RulePack, l: Label) -> bool {
    pack.masks(l)
}

/// 확인용: 마스킹 이미지 위에 정답 박스 (가려짐 초록 / 유출 빨강 / 서명란 가려짐 파랑·덜 가림 주황)
pub fn overlay(
    masked: &RgbImage,
    label: &DocLabel,
    page_no: u32,
    rects: &[[f32; 4]],
    pack: &rulepack::RulePack,
) -> RgbImage {
    let mut img = masked.clone();
    let (w, h) = img.dimensions();
    let mut line = |a: [f32; 2], b: [f32; 2], c: [u8; 3]| {
        let n = ((b[0] - a[0]).abs().max((b[1] - a[1]).abs()) as usize).max(1);
        for i in 0..=n {
            let t = i as f32 / n as f32;
            let (x, y) = (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t);
            for dx in 0..3i32 {
                for dy in 0..3i32 {
                    let (px, py) = (x as i32 + dx - 1, y as i32 + dy - 1);
                    if px >= 0 && py >= 0 && (px as u32) < w && (py as u32) < h {
                        img.put_pixel(px as u32, py as u32, image::Rgb(c));
                    }
                }
            }
        }
    };
    for b in label.boxes.iter().filter(|b| b.page == page_no) {
        let cov = quad_coverage(&b.poly, rects);
        let color = if b.kind.is_some() {
            let owner = b
                .owner
                .map_or("unknown".to_string(), |o| format!("{o:?}").to_lowercase());
            if !pack.masks_signature(&owner) {
                continue;
            }
            if cov >= 0.9 {
                [30, 60, 230]
            } else {
                [255, 140, 0]
            }
        } else if b.negative_id.is_some() {
            // 하드네거티브가 가려졌으면 보라 (오탐)
            if cov >= 0.5 { [200, 0, 200] } else { continue }
        } else if b.span_id.is_some() {
            if b.label.is_some_and(|l| !pack.masks(l)) {
                continue;
            }
            if cov >= 0.9 { [0, 170, 0] } else { [230, 0, 0] }
        } else {
            continue;
        };
        for i in 0..4 {
            line(b.poly[i], b.poly[(i + 1) % 4], color);
        }
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_of_rotated_quad() {
        let q = [[10.0, 10.0], [50.0, 12.0], [49.0, 30.0], [9.0, 28.0]];
        assert!(quad_coverage(&q, &[[0.0, 0.0, 100.0, 100.0]]) > 0.999);
        assert!(quad_coverage(&q, &[]) < 0.001);
        let half = quad_coverage(&q, &[[0.0, 0.0, 29.5, 100.0]]);
        assert!((half - 0.5).abs() < 0.1, "{half}");
    }

    #[test]
    fn guess_boxes_start_at_the_detected_number() {
        let src = |s: &str| s.to_string();
        let mut rects = [
            [300.0, 10.0, 500.0, 40.0], // 번호 탐지
            [180.0, 8.0, 320.0, 42.0],  // 필드: 은행 이름부터 번호 앞머리까지
            [20.0, 10.0, 120.0, 40.0],  // 빈 값: 통째로 왼쪽 (다른 값)
            [180.0, 100.0, 520.0, 130.0], // 잉크: 다른 행
            [180.0, 10.0, 520.0, 40.0], // 다른 라벨
        ];
        let sources = [
            src("탐지 ACCOUNT/Rule"),
            src("필드 ACCOUNT"),
            src("빈 값 ACCOUNT"),
            src("잉크 ACCOUNT"),
            src("필드 NAME"),
        ];
        cut_before_number(&mut rects, &sources, &[src("ACCOUNT")]);
        assert_eq!(rects[1][0], 300.0);
        assert_eq!(rects[2][0], 20.0);
        assert_eq!(rects[3][0], 180.0);
        assert_eq!(rects[4][0], 180.0);
    }

    #[test]
    fn rect_label_from_sources() {
        assert_eq!(rect_label("탐지 SALARY/Rule"), Some("SALARY"));
        assert_eq!(rect_label("필드 NAME"), Some("NAME"));
        assert_eq!(rect_label("서명 줄 이름 NAME"), Some("NAME"));
        assert_eq!(rect_label("VL 전파 PHONE"), Some("PHONE"));
        assert_eq!(rect_label("줄 메움"), None);
        assert_eq!(rect_label("서명란"), None);
    }

    #[test]
    fn align_keeps_ocr_boxes_and_splits_inserts() {
        let bx = |x: f32| [x, 0.0, x + 10.0, 20.0];
        let old: Vec<char> = "A1o3".chars().collect();
        let boxes = vec![bx(0.0), bx(10.0), bx(20.0), bx(30.0)];
        // 바뀐 글자(o → 0)는 같은 박스
        let new: Vec<char> = "A103".chars().collect();
        assert_eq!(
            align_char_boxes(&old, &boxes, &new, [0.0, 0.0, 40.0, 20.0]),
            boxes
        );
        // 끼어든 글자: 박스 사이가 없으면 앞뒤 박스를 합친 범위를 나눔
        let new: Vec<char> = "A1-o3".chars().collect();
        let b = align_char_boxes(&old, &boxes, &new, [0.0, 0.0, 40.0, 20.0]);
        assert_eq!(b.len(), 5);
        assert_eq!(b[0], boxes[0]);
        assert_eq!(b[4], boxes[3]);
        assert!(b.iter().all(|r| r[2] > r[0]));
        // 옛 박스가 없으면 줄 박스를 나눔
        let b = align_char_boxes(&[], &[], &new, [0.0, 0.0, 50.0, 20.0]);
        assert_eq!(b[1], [10.0, 0.0, 20.0, 20.0]);
        assert!(align_char_boxes(&old, &boxes, &[], [0.0, 0.0, 1.0, 1.0]).is_empty());
    }

    #[test]
    fn find_term_ignores_space_and_case() {
        assert_eq!(
            find_term("성명: 홍 길동 (홍길동)", "홍길동"),
            vec![(4, 7), (10, 12)]
        );
        assert_eq!(find_term("Email ABC@x.kr", "abc@X.KR"), vec![(6, 13)]);
        assert!(find_term("홍길", "홍길동").is_empty());
    }

    #[test]
    fn clean_vlm_output() {
        assert_eq!(
            clean_vlm_line("  \"월급 2,000,000원\"\n"),
            "월급 2,000,000원"
        );
        assert_eq!(clean_vlm_line("```\n주소:  서울\n```"), "주소: 서울");
    }

    #[test]
    fn find_flat_ignores_spaces() {
        let v: Vec<char> = "1,000,000".chars().collect();
        assert_eq!(find_flat("상여금 1, 000 ,000원", &v), vec![(4, 14)]);
        assert!(find_flat("상여금 100,000원", &v).is_empty());
    }

    fn ocr_line(text: &str, y: f32, h: f32, conf: f32) -> ocr::OcrLine {
        let n = text.chars().count().max(1);
        ocr::OcrLine {
            text: text.into(),
            confidence: conf,
            poly: [[100.0, y], [300.0, y], [300.0, y + h], [100.0, y + h]],
            char_boxes: (0..n)
                .map(|i| {
                    let x = 100.0 + 200.0 * i as f32 / n as f32;
                    [x, y, x + 200.0 / n as f32, y + h]
                })
                .collect(),
        }
    }

    #[test]
    fn vl_targets_need_low_conf_hand_and_field_overlap() {
        let img = RgbImage::from_pixel(400, 400, image::Rgb([255, 255, 255]));
        let page = OcrPage {
            width: 400,
            height: 400,
            lines: vec![
                ocr_line("인쇄 줄 1", 10.0, 20.0, 0.99),
                ocr_line("인쇄 줄 2", 40.0, 20.0, 0.99),
                ocr_line("손글씨 값", 70.0, 30.0, 0.6), // 대상: 낮은 신뢰도·키 큰 줄·필드 영역과 겹침
                ocr_line("손글씨 값 영역 밖", 110.0, 30.0, 0.6), // 필드 영역과 안 겹침
                ocr_line("키 큰 인쇄", 150.0, 30.0, 0.95), // 신뢰도 높음
                ocr_line("낮은 인쇄", 190.0, 20.0, 0.6), // 손글씨 아님 (높이 보통·색 잉크 없음)
            ],
            replaced: Vec::new(),
        };
        let v = rulepack::VlDef {
            max_conf: 0.9,
            hand_min_h: 1.15,
            hand_color_frac: 0.2,
            overlap: 0.3,
            pad_h: 0.3,
            max_lines: 30,
            propagate: true,
        };
        let regions = [
            [120.0, 72.0, 280.0, 98.0],
            [120.0, 152.0, 280.0, 178.0],
            [120.0, 192.0, 280.0, 208.0],
        ];
        assert_eq!(vl_targets(&img, &page, &regions, &v), vec![2]);
        let one = rulepack::VlDef { max_lines: 0, ..v };
        assert!(vl_targets(&img, &page, &regions, &one).is_empty());
    }
}
