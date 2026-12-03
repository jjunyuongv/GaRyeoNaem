//! OCR 진단 (`pii-mask ocr-diag`, 개발용 세트만): 정답 PII 값 박스마다 OCR이 읽은 글자를 비교해
//! 오인식·미검출 사례를 잘라 모으고(`<out>/crops/`), 분류 표와 PII 값 CER 집계를 `<out>/summary.md`·`cases.json`에 쓴다.
//!
//! - 탐지·마스킹은 `run-images`와 같은 경로(규칙+NER, **SLM 끔**)로 돌려 유출 여부·실패 유형을 함께 적는다
//! - 사례 = 읽은 값이 정답과 다르거나(편집 > 0), 쪽 텍스트에 값이 온전히 나오지 않은 span.
//!   `cases.json`에는 값 박스에 걸친 OCR 줄 텍스트(`ocr_lines`)도 남긴다 (합성 값, git 제외 폴더 — 표에는 쓰지 않음)
//! - 팩스(D4): 입력 파일의 dpi 메타데이터(PNG pHYs·JPEG JFIF)와 줄 반복(세로 200×100dpi를 정사각 픽셀로 되돌린 흔적),
//!   앱이 OCR 전에 비율을 복원하는지(현재 없음)를 쪽마다 적는다
//! - 평가용 세트(`eval*`·`text_*`·holdout)는 거부한다 (CLAUDE.md: 평가 세트는 건수만)
//! - 결과는 `results/`(git 제외)에만 쓴다. 표에는 틀린 글자 쌍만 적고 값 전체는 적지 않는다

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use eval::Pipeline;
use eval::image::{DiffStats, process_page, scored_label, span_outcomes};
use eval::ocr_quality::{Op, ValueRead, read_values};
use image::{Rgb, RgbImage};
use pii_core::DocLabel;
use serde::Serialize;

pub struct Options {
    pub sets: Vec<PathBuf>,
    pub out: PathBuf,
    pub pack: PathBuf,
    pub ocr: ocr::OcrOptions,
    /// 손글씨 저신뢰 줄 잘라 저장할 폴더 (외부 OCR 비교 실측용)
    pub hand_lines: Option<PathBuf>,
}

/// 저신뢰로 보는 줄 신뢰도 (지금 재인식 기준 `OcrOptions::CURRENT.reread_below`와 같음)
const LOW_CONF: f32 = 0.9;

/// 손글씨 값 하나의 잘라낸 줄 (hand_lines.json — 합성 값, git 제외 폴더)
#[derive(Debug, Serialize)]
struct HandLine {
    id: String,
    set: String,
    doc: String,
    difficulty: String,
    page: u32,
    label: String,
    /// "저신뢰 줄" 또는 "줄 없음 (정답 박스 잘라냄)"
    kind: String,
    truth: String,
    /// 지금 OCR이 읽은 줄 텍스트 (잘라낸 줄 순서대로 이어 붙임)
    ocr_text: String,
    /// 지금 OCR이 읽은 값 (정답과 가장 가까운 부분)과 편집 수
    ocr_read: String,
    ocr_edits: usize,
    chars: usize,
    conf: Option<f32>,
    crops: Vec<String>,
}

/// 재인식으로 바뀐 줄인가 (재인식 전 원래 줄과 많이 겹침)
fn was_reread(page: &ocr::OcrPage, line: &ocr::OcrLine) -> bool {
    let r = poly_rect(&line.poly);
    page.replaced.iter().any(|o| {
        let q = poly_rect(&o.poly);
        let iw = (r[2].min(q[2]) - r[0].max(q[0])).max(0.0);
        let ih = (r[3].min(q[3]) - r[1].max(q[1])).max(0.0);
        let a = (r[2] - r[0]) * (r[3] - r[1]);
        a > 0.0 && iw * ih >= 0.5 * a
    })
}

fn poly_rect(q: &[[f32; 2]; 4]) -> [f32; 4] {
    let xs = q.iter().map(|p| p[0]);
    let ys = q.iter().map(|p| p[1]);
    [
        xs.clone().fold(f32::MAX, f32::min),
        ys.clone().fold(f32::MAX, f32::min),
        xs.fold(f32::MIN, f32::max),
        ys.fold(f32::MIN, f32::max),
    ]
}

/// 사례 하나 (cases.json·표 한 줄)
#[derive(Debug, Serialize)]
struct Case {
    set: String,
    doc: String,
    difficulty: String,
    page: u32,
    label: String,
    source: String,
    hand: bool,
    char_kind: String,
    box_h: f32,
    fax_mode: Option<String>,
    kind: String,
    wrong: Vec<String>,
    edits: usize,
    chars: usize,
    conf: Option<f32>,
    outcome: String,
    /// 값 박스에 걸친 OCR 줄 텍스트 (진단용, cases.json에만)
    ocr_lines: Vec<String>,
    crop: String,
}

/// 집계 (난이도별)
#[derive(Default)]
struct Agg {
    edits: usize,
    chars: usize,
    hand: (usize, usize),
    print: (usize, usize),
    /// 글자 종류 → (틀림 = 바꿈+빠짐, 정답 글자 수)
    class: BTreeMap<&'static str, (usize, usize)>,
    insert: usize,
    /// 높이 구간 → (편집, 글자)
    height: BTreeMap<usize, (usize, usize)>,
    /// 신뢰도 구간 → (편집, 글자, 값 수)
    conf: BTreeMap<usize, (usize, usize, usize)>,
    /// 혼동 → 건수
    confusion: BTreeMap<String, usize>,
    values: usize,
    wrong_values: usize,
}

const HEIGHT_BINS: [f32; 5] = [20.0, 24.0, 28.0, 32.0, 40.0];
const CONF_BINS: [f32; 3] = [0.8, 0.9, 0.95];

fn bin(v: f32, edges: &[f32]) -> usize {
    edges.iter().take_while(|e| v >= **e).count()
}

fn height_name(i: usize) -> String {
    match i {
        0 => format!("< {}", HEIGHT_BINS[0]),
        i if i == HEIGHT_BINS.len() => format!("≥ {}", HEIGHT_BINS[i - 1]),
        i => format!("{}–{}", HEIGHT_BINS[i - 1], HEIGHT_BINS[i]),
    }
}

fn conf_name(i: usize) -> String {
    match i {
        usize::MAX => "OCR 줄 없음".into(),
        0 => format!("< {}", CONF_BINS[0]),
        i if i == CONF_BINS.len() => format!("≥ {}", CONF_BINS[i - 1]),
        i => format!("{}–{}", CONF_BINS[i - 1], CONF_BINS[i]),
    }
}

fn char_class(c: char) -> &'static str {
    if c.is_ascii_digit() {
        "숫자"
    } else if ('가'..='힣').contains(&c) || ('ㄱ'..='ㅣ').contains(&c) {
        "한글"
    } else if c.is_ascii_alphabetic() {
        "영문"
    } else {
        "기호"
    }
}

fn value_kind(chars: &[char]) -> String {
    let mut k: Vec<&str> = Vec::new();
    for c in chars {
        let x = char_class(*c);
        if x != "기호" && !k.contains(&x) {
            k.push(x);
        }
    }
    k.sort_by_key(|x| ["숫자", "한글", "영문"].iter().position(|y| y == x));
    if k.is_empty() {
        "기호".into()
    } else {
        k.join("+")
    }
}

fn show(c: char) -> String {
    match c {
        '|' => "\\|".into(),
        c => c.to_string(),
    }
}

fn op_text(o: &Op) -> Option<String> {
    match o {
        Op::Same(_) => None,
        Op::Sub(a, b) => Some(format!("{}→{}", show(*a), show(*b))),
        Op::Del(a) => Some(format!("{}→∅", show(*a))),
        Op::Ins(b) => Some(format!("∅→{}", show(*b))),
    }
}

fn pct(e: usize, n: usize) -> String {
    if n == 0 {
        "-".into()
    } else {
        format!("{:.1}% ({e}/{n})", 100.0 * e as f64 / n as f64)
    }
}

/// 입력 파일의 dpi 메타데이터 (PNG pHYs 미터당 픽셀 / JPEG JFIF 밀도)
fn file_dpi(path: &Path) -> Result<String> {
    let b = fs::read(path)?;
    if b.starts_with(b"\x89PNG") {
        if let Some(i) = b.windows(4).position(|w| w == b"pHYs")
            && b.len() >= i + 13
        {
            let rd = |o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
            let (x, y, unit) = (rd(i + 4), rd(i + 8), b[i + 12]);
            return Ok(if unit == 1 {
                format!(
                    "PNG {:.0}×{:.0}dpi",
                    f64::from(x) * 0.0254,
                    f64::from(y) * 0.0254
                )
            } else {
                format!("PNG 비율만 {x}:{y}")
            });
        }
        return Ok("없음 (PNG pHYs 없음)".into());
    }
    if b.starts_with(&[0xFF, 0xD8]) {
        if let Some(i) = b.windows(5).position(|w| w == b"JFIF\0")
            && b.len() >= i + 12
        {
            let unit = b[i + 7];
            let x = u16::from_be_bytes([b[i + 8], b[i + 9]]);
            let y = u16::from_be_bytes([b[i + 10], b[i + 11]]);
            return Ok(match unit {
                1 => format!("JPEG {x}×{y}dpi"),
                2 => format!("JPEG {x}×{y}dpcm"),
                _ => format!("JPEG 비율만 {x}:{y}"),
            });
        }
        return Ok("없음 (JFIF 없음)".into());
    }
    Ok("모름".into())
}

/// 세로 줄이 두 줄씩 똑같은가 (팩스 일반 모드 200×100dpi를 줄 반복으로 정사각 픽셀로 되돌린 흔적)
fn rows_doubled(img: &RgbImage) -> bool {
    let (w, h) = img.dimensions();
    if h < 2 || h % 2 != 0 {
        return false;
    }
    let raw = img.as_raw();
    let row = (w * 3) as usize;
    raw.chunks_exact(row * 2).all(|p| p[..row] == p[row..])
}

/// 정답 박스 주변을 잘라 박스 테두리(빨강)를 그린다. 작은 조각은 2배 (최근접 확대 — 픽셀 그대로)
fn crop(img: &RgbImage, polys: &[[[f32; 2]; 4]], box_h: f32) -> RgbImage {
    let (w, h) = img.dimensions();
    let xs = polys.iter().flat_map(|q| q.iter().map(|p| p[0]));
    let ys = polys.iter().flat_map(|q| q.iter().map(|p| p[1]));
    let (x0, x1) = (
        xs.clone().fold(f32::MAX, f32::min),
        xs.fold(f32::MIN, f32::max),
    );
    let (y0, y1) = (
        ys.clone().fold(f32::MAX, f32::min),
        ys.fold(f32::MIN, f32::max),
    );
    let (mw, mh) = (box_h.max(8.0), (0.6 * box_h).max(8.0));
    let cx0 = (x0 - mw).max(0.0) as u32;
    let cy0 = (y0 - mh).max(0.0) as u32;
    let cx1 = ((x1 + mw) as u32).min(w);
    let cy1 = ((y1 + mh) as u32).min(h);
    let mut c = image::imageops::crop_imm(
        img,
        cx0,
        cy0,
        cx1.saturating_sub(cx0).max(1),
        cy1.saturating_sub(cy0).max(1),
    )
    .to_image();
    let red = Rgb([230, 30, 30]);
    for q in polys {
        for i in 0..4 {
            let (a, b) = (q[i], q[(i + 1) % 4]);
            let steps = ((b[0] - a[0]).abs().max((b[1] - a[1]).abs()) as usize).max(1);
            for s in 0..=steps {
                let t = s as f32 / steps as f32;
                let x = a[0] + (b[0] - a[0]) * t - cx0 as f32;
                let y = a[1] + (b[1] - a[1]) * t - cy0 as f32;
                if x >= 0.0 && y >= 0.0 && (x as u32) < c.width() && (y as u32) < c.height() {
                    c.put_pixel(x as u32, y as u32, red);
                }
            }
        }
    }
    if c.height() < 120 {
        let (cw, ch) = c.dimensions();
        c = image::imageops::resize(&c, cw * 2, ch * 2, image::imageops::FilterType::Nearest);
    }
    c
}

/// 조정하지 않는 중간 점검 세트 (사례를 열어보지 않음)
const CHECK_ONLY_SETS: [&str; 2] = ["dev3_s51", "dev4_s52"];

/// 평가용 세트 거부
fn check_dev_set(set: &Path) -> Result<String> {
    let name = set
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let lower = name.to_lowercase();
    if lower.starts_with("eval") || lower.starts_with("text_") || lower.contains("holdout") {
        bail!("평가용 세트는 진단하지 않습니다: {name} (개발용 세트만)");
    }
    // 중간 점검 세트는 결과만 기록하고 사례를 보지 않는다 (CLAUDE.md)
    if CHECK_ONLY_SETS.contains(&lower.as_str()) {
        bail!(
            "중간 점검 세트는 진단하지 않습니다: {name} (조정하지 않는 세트 — run-images 결과만 기록)"
        );
    }
    Ok(name)
}

fn add_read(a: &mut Agg, r: &ValueRead) {
    let (e, n) = (r.edits(), r.chars());
    a.values += 1;
    a.wrong_values += usize::from(e > 0);
    a.edits += e;
    a.chars += n;
    let hp = if r.hand { &mut a.hand } else { &mut a.print };
    hp.0 += e;
    hp.1 += n;
    for c in &r.truth {
        a.class.entry(char_class(*c)).or_default().1 += 1;
    }
    for o in &r.ops {
        match o {
            Op::Sub(t, _) | Op::Del(t) => a.class.entry(char_class(*t)).or_default().0 += 1,
            Op::Ins(_) => a.insert += 1,
            Op::Same(_) => {}
        }
        if let Some(t) = op_text(o) {
            *a.confusion.entry(t).or_default() += 1;
        }
    }
    let hb = a.height.entry(bin(r.box_h, &HEIGHT_BINS)).or_default();
    hb.0 += e;
    hb.1 += n;
    let cb = a
        .conf
        .entry(r.conf.map_or(usize::MAX, |c| bin(c, &CONF_BINS)))
        .or_default();
    cb.0 += e;
    cb.1 += n;
    cb.2 += 1;
}

/// 쪽 하나와 그 입력 정보
struct PageIn {
    image: RgbImage,
    text: ocr::OcrPage,
    file: Option<PathBuf>,
}

/// 팩스 쪽 한 줄
struct FaxRow {
    set: String,
    doc: String,
    page: u32,
    size: (u32, u32),
    dpi: String,
    doubled: bool,
    cer: (usize, usize),
}

pub fn run(o: &Options) -> Result<()> {
    let root = Path::new(".");
    let mut pipe = Pipeline::new(
        &root.join(&o.pack),
        Some(&root.join("models/ner/koelectra-ko-pii-ner")),
        None,
    )?;
    let engine = ocr::OcrEngine::with_options(
        &ocr::OcrModels::in_dir(&root.join("models/ocr/monkt")),
        o.ocr,
    )?;
    let pdfium = mask::bind_pdfium(root)?;
    let mut cases: Vec<Case> = Vec::new();
    let mut agg: BTreeMap<String, Agg> = BTreeMap::new();
    let mut fax_mode_agg: BTreeMap<&'static str, Agg> = BTreeMap::new();
    let mut fax: Vec<FaxRow> = Vec::new();
    let mut hand_lines: Vec<HandLine> = Vec::new();
    if let Some(d) = &o.hand_lines {
        fs::create_dir_all(d)?;
    }
    for set in &o.sets {
        let set_name = check_dev_set(set)?;
        let crop_dir = o.out.join("crops").join(&set_name);
        fs::create_dir_all(&crop_dir)?;
        let manifest = fs::read_to_string(set.join("manifest.jsonl")).context("manifest.jsonl")?;
        for line in manifest.lines().filter(|l| !l.trim().is_empty()) {
            let m: serde_json::Value = serde_json::from_str(line)?;
            let label: DocLabel = serde_json::from_str(&fs::read_to_string(
                set.join(m["label_file"].as_str().unwrap_or_default()),
            )?)?;
            let mut pages: Vec<PageIn> = Vec::new();
            if let Some(pdf) = m["pdf"].as_str() {
                for p in mask::read_pdf(&pdfium, &fs::read(set.join(pdf))?, 200.0)? {
                    pages.push(PageIn {
                        image: p.image,
                        text: p.text,
                        file: None,
                    });
                }
            } else {
                for pg in m["pages"].as_array().into_iter().flatten() {
                    let file = set.join(pg["file"].as_str().unwrap_or_default());
                    // run-images와 같은 경로 (OCR 입력만 전처리, 이미지는 원본)
                    let (image, text, _, _) =
                        eval::image::ocr_image(&engine, &file, &mut DiffStats::default())?;
                    pages.push(PageIn {
                        image,
                        text,
                        file: Some(file),
                    });
                }
            }
            let diff = label.difficulty.clone();
            for (pi, p) in pages.into_iter().enumerate() {
                let page_no = pi as u32;
                let doubled = diff == "D4" && rows_doubled(&p.image);
                let fax_mode = (diff == "D4").then(|| {
                    if doubled {
                        "일반 200×100dpi (줄 반복)".to_string()
                    } else {
                        "고화질 200×200dpi".to_string()
                    }
                });
                let size = p.image.dimensions();
                // 외부 OCR 비교용 입력 = 지금 OCR 입력과 같은 전처리 (빨간색 약화)
                let ocr_in = o.hand_lines.as_ref().map(|_| {
                    let mut v = p.image.clone();
                    if o.ocr.red_suppress {
                        ocr::prep::suppress_red(&mut v);
                    }
                    v
                });
                let mut dummy = DiffStats::default();
                let run = process_page(&mut pipe, &p.image, p.text, &mut dummy)?;
                let outcomes = span_outcomes(&label, page_no, &run, &pipe.pack);
                let pack = &pipe.pack;
                let reads = read_values(&label, page_no, &run.text, |l| scored_label(pack, l));
                if let (Some(dir), Some(vin)) = (&o.hand_lines, &ocr_in) {
                    for r in reads.iter().filter(|r| r.hand) {
                        let id = format!("{}_p{}_s{}", label.doc_id, pi + 1, r.span_id);
                        let mut crops = Vec::new();
                        let mut texts = Vec::new();
                        let kind = if r.no_line {
                            // OCR 줄 없음: 정답 박스 둘레를 줄처럼 잘라냄 (파이프라인은 위치를 모름 — 상한 참고용)
                            let rects: Vec<[f32; 4]> = label
                                .boxes
                                .iter()
                                .filter(|b| b.page == page_no && b.span_id == Some(r.span_id))
                                .map(|b| poly_rect(&b.poly))
                                .collect();
                            let Some(u) = rects.iter().copied().reduce(|a, b| {
                                [
                                    a[0].min(b[0]),
                                    a[1].min(b[1]),
                                    a[2].max(b[2]),
                                    a[3].max(b[3]),
                                ]
                            }) else {
                                continue;
                            };
                            let (mx, my) = (0.3 * r.box_h, 0.25 * r.box_h);
                            let q = [
                                [u[0] - mx, u[1] - my],
                                [u[2] + mx, u[1] - my],
                                [u[2] + mx, u[3] + my],
                                [u[0] - mx, u[3] + my],
                            ];
                            if let Some(c) = ocr::prep::quad_crop(vin, &q) {
                                let f = format!("{id}_0.png");
                                c.save(dir.join(&f))?;
                                crops.push(f);
                            }
                            "줄 없음 (정답 박스 잘라냄)"
                        } else {
                            for (k, &li) in r.lines.iter().enumerate() {
                                let l = &run.text.lines[li];
                                if l.confidence >= LOW_CONF && !was_reread(&run.text, l) {
                                    continue;
                                }
                                if let Some(c) = ocr::prep::quad_crop(vin, &l.poly) {
                                    let f = format!("{id}_{k}.png");
                                    c.save(dir.join(&f))?;
                                    crops.push(f);
                                    texts.push(l.text.clone());
                                }
                            }
                            "저신뢰 줄"
                        };
                        if crops.is_empty() {
                            continue;
                        }
                        hand_lines.push(HandLine {
                            id,
                            set: set_name.clone(),
                            doc: label.doc_id.clone(),
                            difficulty: diff.clone(),
                            page: page_no + 1,
                            label: eval::label_key(r.label),
                            kind: kind.into(),
                            truth: r.truth.iter().collect(),
                            ocr_text: texts.join(" "),
                            ocr_read: r.read.iter().collect(),
                            ocr_edits: r.edits(),
                            chars: r.chars(),
                            conf: r.conf,
                            crops,
                        });
                    }
                }
                let mut page_cer = (0, 0);
                for r in &reads {
                    add_read(agg.entry(diff.clone()).or_default(), r);
                    if diff == "D4" {
                        let k = if doubled { "일반" } else { "고화질" };
                        add_read(fax_mode_agg.entry(k).or_default(), r);
                    }
                    page_cer.0 += r.edits();
                    page_cer.1 += r.chars();
                    let oc = outcomes.iter().find(|x| x.span_id == r.span_id);
                    let in_text = oc.is_some_and(|x| x.in_text);
                    if r.edits() == 0 && in_text {
                        continue;
                    }
                    let Some(span) = label.spans.iter().find(|s| s.id == r.span_id) else {
                        continue;
                    };
                    let kind = if r.no_line {
                        "미검출 (값 박스에 OCR 줄 없음)"
                    } else if r.edits() > 0 {
                        "오인식"
                    } else {
                        "값은 맞게 읽음 (쪽 텍스트 불일치)"
                    };
                    let lk = eval::label_key(r.label);
                    let crop_name = format!("{}_p{}_s{}_{lk}.png", label.doc_id, pi + 1, r.span_id);
                    let polys: Vec<[[f32; 2]; 4]> = label
                        .boxes
                        .iter()
                        .filter(|b| b.page == page_no && b.span_id == Some(r.span_id))
                        .map(|b| b.poly)
                        .collect();
                    crop(&p.image, &polys, r.box_h).save(crop_dir.join(&crop_name))?;
                    let wrong: Vec<String> = r.ops.iter().filter_map(op_text).collect();
                    cases.push(Case {
                        set: set_name.clone(),
                        doc: label.doc_id.clone(),
                        difficulty: diff.clone(),
                        page: page_no + 1,
                        label: lk,
                        source: span.source.clone(),
                        hand: r.hand,
                        char_kind: value_kind(&r.truth),
                        box_h: r.box_h,
                        fax_mode: fax_mode.clone(),
                        kind: kind.into(),
                        wrong,
                        edits: r.edits(),
                        chars: r.chars(),
                        conf: r.conf,
                        outcome: oc
                            .and_then(|x| x.failure)
                            .map_or("가림".into(), |f| format!("유출: {f}")),
                        ocr_lines: r
                            .lines
                            .iter()
                            .map(|i| run.text.lines[*i].text.clone())
                            .collect(),
                        crop: format!("crops/{set_name}/{crop_name}"),
                    });
                }
                if diff == "D4" {
                    fax.push(FaxRow {
                        set: set_name.clone(),
                        doc: label.doc_id.clone(),
                        page: page_no + 1,
                        size,
                        dpi: match &p.file {
                            Some(f) => file_dpi(f)?,
                            None => "-".into(),
                        },
                        doubled,
                        cer: page_cer,
                    });
                }
            }
            println!("{set_name} {} 완료", label.doc_id);
        }
    }
    fs::create_dir_all(&o.out)?;
    if let Some(d) = &o.hand_lines {
        fs::write(
            d.join("hand_lines.json"),
            serde_json::to_vec_pretty(&hand_lines)?,
        )?;
        println!("손글씨 줄 {}건 저장: {}", hand_lines.len(), d.display());
    }
    fs::write(o.out.join("cases.json"), serde_json::to_vec_pretty(&cases)?)?;
    let md = summary(o, &agg, &fax_mode_agg, &fax, &cases);
    fs::write(o.out.join("summary.md"), &md)?;
    println!("{md}");
    println!("저장: {}", o.out.join("summary.md").display());
    Ok(())
}

fn summary(
    o: &Options,
    agg: &BTreeMap<String, Agg>,
    fax_mode: &BTreeMap<&'static str, Agg>,
    fax: &[FaxRow],
    cases: &[Case],
) -> String {
    let mut s = String::new();
    let sets: Vec<String> = o.sets.iter().map(|p| p.display().to_string()).collect();
    let _ = writeln!(s, "# OCR 진단 — 개발용 세트 {}\n", sets.join(", "));
    let _ = writeln!(
        s,
        "- 팩 `{}`, 탐지는 규칙+NER (SLM 끔 — 유출 여부의 민감정보 라벨만 영향), OCR PP-OCRv5 — {}",
        o.pack.display(),
        o.ocr.describe()
    );
    let _ = writeln!(
        s,
        "- PII 값 CER = 정답 값 박스에 걸친 OCR 줄 텍스트 중 정답과 가장 가까운 부분 문자열과 정답의 편집 거리 / 정답 글자 수 (`eval::ocr_quality`, 공백 제외·전각→반각). D0는 PDF 텍스트 레이어라 측정 오차 확인용 (0에 가까워야 함)\n"
    );
    // 1. 난이도별 CER
    let _ = writeln!(s, "## 1. 난이도별 PII 값 CER\n");
    let _ = writeln!(
        s,
        "| 난이도 | 값 수 | 틀린 값 | CER 전체 | 인쇄 | 손글씨 | 숫자 (바꿈+빠짐) | 한글 | 영문 | 기호 | 끼어든 글자 |"
    );
    let _ = writeln!(s, "|---|---:|---:|---|---|---|---|---|---|---|---:|");
    let mut total = Agg::default();
    let row = |s: &mut String, name: &str, a: &Agg| {
        let c = |k: &str| a.class.get(k).copied().unwrap_or_default();
        let _ = writeln!(
            s,
            "| {name} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            a.values,
            a.wrong_values,
            pct(a.edits, a.chars),
            pct(a.print.0, a.print.1),
            pct(a.hand.0, a.hand.1),
            pct(c("숫자").0, c("숫자").1),
            pct(c("한글").0, c("한글").1),
            pct(c("영문").0, c("영문").1),
            pct(c("기호").0, c("기호").1),
            a.insert
        );
    };
    for (d, a) in agg {
        row(&mut s, d, a);
        merge(&mut total, a);
    }
    row(&mut s, "전체", &total);
    for (k, a) in fax_mode {
        row(&mut s, &format!("D4 {k}"), a);
    }
    // 2. 높이·신뢰도
    let _ = writeln!(
        s,
        "\n## 2. 값 박스 높이(px)별 CER\n\n박스 높이 = 정답 값 박스 윗변·아랫변 사이 (입력 이미지 픽셀). 팩스 일반 모드는 세로 실해상도가 절반\n"
    );
    let ds: Vec<&String> = agg.keys().collect();
    let _ = writeln!(
        s,
        "| 높이 | {} | 전체 |",
        ds.iter()
            .map(|d| d.as_str())
            .collect::<Vec<_>>()
            .join(" | ")
    );
    let _ = writeln!(s, "|---|{}---|", "---|".repeat(ds.len()));
    for hb in 0..=HEIGHT_BINS.len() {
        let mut line = format!("| {} |", height_name(hb));
        let (mut te, mut tn) = (0, 0);
        for d in &ds {
            let (e, n) = agg[*d].height.get(&hb).copied().unwrap_or_default();
            te += e;
            tn += n;
            let _ = write!(line, " {} |", pct(e, n));
        }
        let _ = writeln!(s, "{line} {} |", pct(te, tn));
    }
    let _ = writeln!(
        s,
        "\n## 3. OCR 줄 신뢰도별 CER (값 박스에 걸친 OCR 줄의 최저 신뢰도)\n"
    );
    let _ = writeln!(s, "| 신뢰도 | 값 수 | CER |");
    let _ = writeln!(s, "|---|---:|---|");
    for cb in (0..=CONF_BINS.len()).chain([usize::MAX]) {
        let (e, n, v) = total.conf.get(&cb).copied().unwrap_or_default();
        let _ = writeln!(s, "| {} | {v} | {} |", conf_name(cb), pct(e, n));
    }
    // 4. 혼동
    let _ = writeln!(
        s,
        "\n## 4. 자주 틀린 글자 (정답→읽은 글자, ∅ = 없음, 상위 25)\n"
    );
    let mut conf: Vec<(&String, &usize)> = total.confusion.iter().collect();
    conf.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let _ = writeln!(s, "| 혼동 | 건수 | 난이도별 |");
    let _ = writeln!(s, "|---|---:|---|");
    for (k, n) in conf.iter().take(25) {
        let by: Vec<String> = agg
            .iter()
            .filter_map(|(d, a)| a.confusion.get(*k).map(|c| format!("{d} {c}")))
            .collect();
        let _ = writeln!(s, "| `{k}` | {n} | {} |", by.join(", "));
    }
    // 5. 사례 집계
    let _ = writeln!(s, "\n## 5. 사례 집계 (오인식·미검출 span)\n");
    let mut by_kind: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut by_label: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for c in cases {
        *by_kind
            .entry((c.kind.clone(), c.difficulty.clone()))
            .or_default() += 1;
        let e = by_label.entry(c.label.clone()).or_default();
        e.0 += 1;
        e.1 += usize::from(c.outcome != "가림");
    }
    let _ = writeln!(
        s,
        "| 유형 | {} | 계 |",
        ds.iter()
            .map(|d| d.as_str())
            .collect::<Vec<_>>()
            .join(" | ")
    );
    let _ = writeln!(s, "|---|{}---:|", "---:|".repeat(ds.len()));
    let kinds: Vec<String> = {
        let mut k: Vec<String> = by_kind.keys().map(|x| x.0.clone()).collect();
        k.dedup();
        k
    };
    for k in &kinds {
        let mut line = format!("| {k} |");
        let mut t = 0;
        for d in &ds {
            let n = by_kind
                .get(&(k.clone(), (*d).clone()))
                .copied()
                .unwrap_or(0);
            t += n;
            let _ = write!(line, " {n} |");
        }
        let _ = writeln!(s, "{line} {t} |");
    }
    let _ = writeln!(s, "\n| 라벨 | 사례 | 그중 유출 |");
    let _ = writeln!(s, "|---|---:|---:|");
    for (l, (n, k)) in &by_label {
        let _ = writeln!(s, "| {l} | {n} | {k} |");
    }
    // 5-1. 원인 후보 (틀린 글자 모양으로만 나눔, 위에서부터 먼저 맞는 것)
    let _ = writeln!(
        s,
        "\n### 원인 후보 (틀린 글자 모양 기준, 위에서부터 먼저 맞는 분류)\n\n| 원인 후보 | 틀린 값 | 편집 | 그중 유출 | {} |",
        ds.iter()
            .map(|d| d.as_str())
            .collect::<Vec<_>>()
            .join(" | ")
    );
    let _ = writeln!(s, "|---|---:|---:|---:|{}", "---:|".repeat(ds.len()));
    let mut by_cause: BTreeMap<&str, CauseRow> = BTreeMap::new();
    for c in cases {
        let e = by_cause.entry(cause(c)).or_default();
        e.0 += 1;
        e.1 += c.edits;
        e.2 += usize::from(c.outcome != "가림");
        *e.3.entry(c.difficulty.clone()).or_default() += 1;
    }
    for (k, (n, e, l, d)) in &by_cause {
        let per: Vec<String> = ds
            .iter()
            .map(|x| d.get(*x).copied().unwrap_or(0).to_string())
            .collect();
        let _ = writeln!(s, "| {k} | {n} | {e} | {l} | {} |", per.join(" | "));
    }
    // 6. 팩스
    let _ = writeln!(s, "\n## 6. 팩스(D4) 입력 해상도와 비율 복원\n");
    let _ = writeln!(
        s,
        "- 앱은 입력 파일의 dpi를 읽지 않고, OCR에 넣기 전에 가로·세로 비율을 복원하는 처리도 없다 (`ocr::OcrEngine::recognize`에 이미지 그대로). 아래 \"OCR 입력\"은 파일 크기 그대로"
    );
    let _ = writeln!(
        s,
        "- 합성 생성기(`synth::degrade` D4)가 일반 모드를 세로 절반으로 줄여 이진화한 뒤 **줄 반복으로 정사각 픽셀로 되돌려** 저장한다 → OCR이 받는 이미지는 비율은 맞지만 세로 정보는 절반\n"
    );
    let _ = writeln!(
        s,
        "| 세트 | 문서 | 쪽 | 크기 (OCR 입력) | 파일 dpi 메타데이터 | 줄 반복 (일반 모드) | 앱의 비율 복원 | 쪽 PII 값 CER |"
    );
    let _ = writeln!(s, "|---|---|---:|---|---|---|---|---|");
    for f in fax {
        let _ = writeln!(
            s,
            "| {} | {} | {} | {}×{} | {} | {} | 없음 | {} |",
            f.set,
            f.doc,
            f.page,
            f.size.0,
            f.size.1,
            f.dpi,
            if f.doubled {
                "예 (세로 실해상도 100dpi)"
            } else {
                "아니오 (200×200)"
            },
            pct(f.cer.0, f.cer.1)
        );
    }
    // 7. 사례 표
    let _ = writeln!(
        s,
        "\n## 7. 사례 ({}건, 개발용 세트 — 그림은 정답 박스 빨강 테두리, 작은 조각은 2배)\n",
        cases.len()
    );
    let _ = writeln!(
        s,
        "| 세트 | 문서 | 난이도 | 쪽 | 라벨 | 출처 | 손글씨 | 문자 | 높이px | 팩스 | 유형 | 틀린 글자 | CER | 신뢰도 | 결과 | 그림 |"
    );
    let _ = writeln!(
        s,
        "|---|---|---|---:|---|---|---|---|---:|---|---|---|---|---:|---|---|"
    );
    for c in cases {
        let mut wrong = c
            .wrong
            .iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if c.wrong.len() > 6 {
            let _ = write!(wrong, " …+{}", c.wrong.len() - 6);
        }
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {:.0} | {} | {} | {} | {} | {} | {} | [보기]({}) |",
            c.set,
            c.doc,
            c.difficulty,
            c.page,
            c.label,
            c.source,
            if c.hand { "손글씨" } else { "인쇄" },
            c.char_kind,
            c.box_h,
            c.fax_mode.as_deref().unwrap_or("-"),
            c.kind,
            if wrong.is_empty() {
                "-".into()
            } else {
                format!("`{wrong}`")
            },
            pct(c.edits, c.chars),
            c.conf.map_or("-".into(), |x| format!("{x:.2}")),
            c.outcome,
            c.crop
        );
    }
    s
}

/// 원인 후보 한 줄: (틀린 값, 편집, 그중 유출, 난이도 → 건수)
type CauseRow = (usize, usize, usize, BTreeMap<String, usize>);

/// 사례의 원인 후보 (틀린 글자 모양으로만 — 위에서부터 먼저 맞는 것). 이름 빠짐은 대부분 서명·도장이 찍히는 줄
fn cause(c: &Case) -> &'static str {
    let digit_letter = |o: &str| {
        let v: Vec<char> = o.chars().collect();
        v.len() == 3
            && ((v[0].is_ascii_digit() && v[2].is_ascii_alphabetic())
                || (v[0].is_ascii_alphabetic() && v[2].is_ascii_digit()))
    };
    if c.kind.starts_with("미검출") {
        "G 미검출 (OCR 줄 없음)"
    } else if c.wrong.iter().any(|o| o == ",→." || o == ".→,") {
        "A 금액 쉼표↔마침표"
    } else if c.wrong.iter().any(|o| digit_letter(o)) {
        "B 숫자↔영문 (0↔o 등)"
    } else if c.label == "NAME" && !c.wrong.is_empty() && c.wrong.iter().all(|o| o.ends_with("→∅"))
    {
        "C 이름 일부 빠짐 (서명·도장 줄)"
    } else if c.hand {
        "D 손글씨"
    } else if c.fax_mode.as_deref().is_some_and(|m| m.starts_with("일반")) {
        "E 팩스 일반 모드 (인쇄)"
    } else if c.difficulty == "D3" {
        "F D3 사진 (인쇄)"
    } else {
        "H 그 외 인쇄"
    }
}

fn merge(t: &mut Agg, a: &Agg) {
    t.edits += a.edits;
    t.chars += a.chars;
    t.hand.0 += a.hand.0;
    t.hand.1 += a.hand.1;
    t.print.0 += a.print.0;
    t.print.1 += a.print.1;
    t.insert += a.insert;
    t.values += a.values;
    t.wrong_values += a.wrong_values;
    for (k, v) in &a.class {
        let e = t.class.entry(k).or_default();
        e.0 += v.0;
        e.1 += v.1;
    }
    for (k, v) in &a.height {
        let e = t.height.entry(*k).or_default();
        e.0 += v.0;
        e.1 += v.1;
    }
    for (k, v) in &a.conf {
        let e = t.conf.entry(*k).or_default();
        e.0 += v.0;
        e.1 += v.1;
        e.2 += v.2;
    }
    for (k, v) in &a.confusion {
        *t.confusion.entry(k.clone()).or_default() += v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_evaluation_sets() {
        for bad in [
            "data/eval_s42",
            "data/eval2_s46",
            "data/text_s43",
            "data/text_holdout_s48",
        ] {
            assert!(check_dev_set(Path::new(bad)).is_err(), "{bad}");
        }
        assert!(check_dev_set(Path::new("data/dev2_s45")).is_ok());
        assert!(check_dev_set(Path::new("data/dev3_s51")).is_err());
        assert!(check_dev_set(Path::new("data/dev4_s52")).is_err());
    }

    #[test]
    fn detects_row_doubling() {
        let mut img = RgbImage::new(4, 4);
        img.put_pixel(1, 0, Rgb([0, 0, 0]));
        img.put_pixel(1, 1, Rgb([0, 0, 0]));
        assert!(rows_doubled(&img));
        img.put_pixel(2, 3, Rgb([9, 9, 9]));
        assert!(!rows_doubled(&img));
    }

    #[test]
    fn classifies_values_and_bins() {
        let v: Vec<char> = "010-1234 Kim 김".chars().collect();
        assert_eq!(value_kind(&v), "숫자+한글+영문");
        assert_eq!(bin(19.0, &HEIGHT_BINS), 0);
        assert_eq!(bin(24.0, &HEIGHT_BINS), 2);
        assert_eq!(bin(50.0, &HEIGHT_BINS), 5);
        assert_eq!(op_text(&Op::Sub('1', '|')), Some("1→\\|".into()));
    }
}
