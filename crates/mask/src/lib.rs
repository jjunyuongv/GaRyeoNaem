//! 마스킹 (PLAN.md 12단계)
//!
//! - 쪽 텍스트: OCR(또는 PDF 텍스트 레이어) 줄을 읽기 순서로 이어 붙인다 — 같은 높이의 줄은 탭(표 칸), 행은 줄바꿈.
//!   글자마다 박스를 들고 있어 탐지 위치 → 박스로 바꾼다
//! - 이미지: 탐지 글자 박스를 줄마다 합친 사각형 + 여백 → 검은 상자. 서명란 영역도 소속 정책대로 검게
//! - PDF: **래스터화한 쪽 이미지만으로 새 PDF**를 만든다 → 텍스트 레이어·문서 정보·XMP·주석·양식 필드·책갈피·첨부가
//!   원본에서 넘어오지 않음 (새 문서, 원본 객체 복사 없음, XMP 끔)

pub mod shape;

use std::path::{Path, PathBuf};

use image::RgbImage;
use krilla::geom::{Size, Transform};
use krilla::image::Image;
use krilla::page::PageSettings;
use krilla::{Document, SerializeSettings};
use ocr::{OcrLine, OcrPage};
use pdfium_render::prelude::*;
use pii_core::Detection;

#[derive(Debug, thiserror::Error)]
pub enum MaskError {
    #[error("PDF 처리 실패: {0}")]
    Pdf(String),
    #[error(
        "pdfium 라이브러리를 찾지 못했습니다 (vendor/pdfium/bin/pdfium.dll 또는 PDFIUM_DYNAMIC_LIB_PATH)"
    )]
    NoPdfium,
}

/// 읽기 순서로 이은 쪽 텍스트 + 글자마다 박스 (구분자 탭·줄바꿈은 None)
#[derive(Debug, Clone, Default)]
pub struct PageText {
    pub text: String,
    pub boxes: Vec<Option<[f32; 4]>>,
    /// 글자마다 줄 번호 (구분자는 앞 줄)
    pub line_of: Vec<usize>,
    /// OCR 줄마다 그 줄의 첫 글자가 쪽 텍스트에서 놓인 글자 위치 (줄 번호 → 위치)
    pub line_start: Vec<usize>,
}

impl PageText {
    /// OCR 줄 `line`의 `ci`번째 글자가 쪽 텍스트에서 놓인 글자 위치
    pub fn pos(&self, line: usize, ci: usize) -> Option<usize> {
        self.line_start.get(line).map(|s| s + ci)
    }
}

fn rect_of(poly: &[[f32; 2]; 4]) -> [f32; 4] {
    let xs = poly.iter().map(|p| p[0]);
    let ys = poly.iter().map(|p| p[1]);
    [
        xs.clone().fold(f32::MAX, f32::min),
        ys.clone().fold(f32::MAX, f32::min),
        xs.fold(f32::MIN, f32::max),
        ys.fold(f32::MIN, f32::max),
    ]
}

/// OCR 줄들 → 읽기 순서 쪽 텍스트 (y 중심이 줄 높이 절반 안이면 같은 행 → x 순서, 탭으로 이음)
pub fn page_text(page: &OcrPage) -> PageText {
    // 쪽 기울기: 긴 줄 박스 윗변 기울기의 중앙값 → 기울기를 뺀 y로 행을 묶는다
    // (회전·원근 쪽에서 오른쪽 칸이 아래로 처져 키 칸과 값 칸이 다른 행으로 갈라지지 않게)
    let mut slopes: Vec<f32> = page
        .lines
        .iter()
        .filter_map(|l| {
            let dx = l.poly[1][0] - l.poly[0][0];
            (dx > 80.0).then(|| (l.poly[1][1] - l.poly[0][1]) / dx)
        })
        .collect();
    slopes.sort_by(f32::total_cmp);
    let slope = slopes.get(slopes.len() / 2).copied().unwrap_or(0.0);
    let ycorr = |r: &[f32; 4]| (r[1] + r[3]) / 2.0 - slope * (r[0] + r[2]) / 2.0;
    let mut idx: Vec<(usize, [f32; 4])> = page
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| (i, rect_of(&l.poly)))
        .collect();
    idx.sort_by(|a, b| ycorr(&a.1).total_cmp(&ycorr(&b.1)));
    let mut rows: Vec<Vec<(usize, [f32; 4])>> = Vec::new();
    for it in idx {
        let cy = ycorr(&it.1);
        let h = it.1[3] - it.1[1];
        match rows.last_mut() {
            Some(row)
                if row
                    .iter()
                    .any(|r| (ycorr(&r.1) - cy).abs() < 0.5 * h.min(r.1[3] - r.1[1]).max(4.0)) =>
            {
                row.push(it)
            }
            _ => rows.push(vec![it]),
        }
    }
    let mut out = PageText {
        line_start: vec![0; page.lines.len()],
        ..PageText::default()
    };
    for (ri, row) in rows.iter_mut().enumerate() {
        row.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
        if ri > 0 {
            out.text.push('\n');
            out.boxes.push(None);
            out.line_of.push(row[0].0);
        }
        for (k, (li, _)) in row.iter().enumerate() {
            if k > 0 {
                out.text.push('\t');
                out.boxes.push(None);
                out.line_of.push(*li);
            }
            let line: &OcrLine = &page.lines[*li];
            out.line_start[*li] = out.boxes.len();
            for (ci, ch) in line.text.chars().enumerate() {
                out.text.push(ch);
                out.boxes.push(line.char_boxes.get(ci).copied());
                out.line_of.push(*li);
            }
        }
    }
    out
}

/// 탐지 → 검은 상자 사각형 (줄마다 글자 박스 합 + 여백)
pub fn detection_rects(pt: &PageText, dets: &[Detection]) -> Vec<[f32; 4]> {
    let mut out = Vec::new();
    for d in dets {
        // 줄마다 글자 박스를 모아 묶음 사각형으로 (기울어진 줄은 여러 묶음 — ISSUE-005)
        let mut run: Vec<[f32; 4]> = Vec::new();
        let mut cur_line: Option<usize> = None;
        for i in d.start.0..d.end.0.min(pt.boxes.len()) {
            let Some(b) = pt.boxes[i] else { continue };
            let li = pt.line_of[i];
            if cur_line.is_some_and(|l| l != li) {
                out.extend(ocr::segment_rects(run.drain(..)).into_iter().map(pad));
            }
            cur_line = Some(li);
            run.push(b);
        }
        out.extend(ocr::segment_rects(run).into_iter().map(pad));
    }
    out
}

/// 마스크 박스 설정 (팩 `[mask]`): 줄 높이 h 배수
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxOptions {
    pub pad_x_h: f32,
    pub pad_y_h: f32,
    pub merge_gap_h: f32,
    /// 기울어진 긴 줄: 사각형을 줄 높이 × 이 값 폭의 조각으로 나눠 조각마다 그 x 범위의 줄 띠 높이를 쓴다 (0 = 끔).
    /// 하나로 덮으면 왼쪽 끝 띠와 오른쪽 끝 띠를 합친 높이가 되어 윗줄·아랫줄까지 덮음 (dev5_s53 사업주 전화 오탐)
    pub split_h: f32,
}

/// 줄 왼변 길이 (기울어진 줄에서도 글자 높이에 가까움)
fn true_h(poly: &[[f32; 2]; 4]) -> f32 {
    (poly[3][0] - poly[0][0]).hypot(poly[3][1] - poly[0][1])
}

/// [x0, x1]을 폭 `w` 이하의 고른 조각으로 (w ≤ 0이면 통째로)
fn chunks(x0: f32, x1: f32, w: f32) -> Vec<(f32, f32)> {
    if w <= 0.0 || x1 - x0 <= w {
        return vec![(x0, x1)];
    }
    let n = ((x1 - x0) / w).ceil() as usize;
    let step = (x1 - x0) / n as f32;
    (0..n)
        .map(|i| (x0 + i as f32 * step, x0 + (i + 1) as f32 * step))
        .collect()
}

/// 줄 4점의 윗변·아랫변을 x 범위 [x0, x1]에서 본 (가장 위, 가장 아래)
fn line_band(poly: &[[f32; 2]; 4], x0: f32, x1: f32) -> (f32, f32) {
    let at = |a: [f32; 2], b: [f32; 2], x: f32| {
        let dx = b[0] - a[0];
        if dx.abs() < 1.0 {
            a[1].min(b[1])
        } else {
            a[1] + ((x - a[0]) / dx).clamp(0.0, 1.0) * (b[1] - a[1])
        }
    };
    let (t, b) = if poly[0][1] + poly[1][1] <= poly[3][1] + poly[2][1] {
        ((poly[0], poly[1]), (poly[3], poly[2]))
    } else {
        ((poly[3], poly[2]), (poly[0], poly[1]))
    };
    (
        at(t.0, t.1, x0).min(at(t.0, t.1, x1)),
        at(b.0, b.1, x0).max(at(b.0, b.1, x1)),
    )
}

/// 탐지 → 마스크 사각형 (탐지 번호, 사각형) — 팩 `[mask]`가 있을 때 (ISSUE-003·010 박스 부분 가림):
/// - 값을 찾은 줄은 줄 박스 높이 전체(그 x 범위의 윗변~아랫변)를 덮고, 좌우·위아래로 줄 높이 h × 여백
/// - 위아래 여백은 가로로 겹치는 이웃 OCR 줄(줄 중심으로 위·아래 판정, 높이가 3h 넘는 잡음 줄 무시)에서 멈춘다
/// - 같은 줄에서 간격이 h × `merge_gap_h` 이하인 사각형은 합친다 (합친 사각형은 앞 탐지 번호)
pub fn detection_boxes(
    pt: &PageText,
    page: &OcrPage,
    dets: &[Detection],
    o: &BoxOptions,
) -> Vec<(usize, [f32; 4])> {
    let lines: Vec<[f32; 4]> = page.lines.iter().map(|l| rect_of(&l.poly)).collect();
    // (탐지 번호, 줄 번호, 사각형, 줄 높이)
    let mut items: Vec<(usize, usize, [f32; 4], f32)> = Vec::new();
    for (di, d) in dets.iter().enumerate() {
        let mut groups: Vec<(usize, Vec<[f32; 4]>)> = Vec::new();
        for i in d.start.0..d.end.0.min(pt.boxes.len()) {
            let Some(b) = pt.boxes[i] else { continue };
            let li = pt.line_of[i];
            match groups.last_mut() {
                Some((l, v)) if *l == li => v.push(b),
                _ => groups.push((li, vec![b])),
            }
        }
        for (li, bs) in groups {
            let Some(line) = page.lines.get(li) else {
                continue;
            };
            let cw = o.split_h * true_h(&line.poly);
            for seg in ocr::segment_rects(bs.iter().copied()) {
                for (cx0, cx1) in chunks(seg[0], seg[2], cw) {
                    // 조각으로 나눴으면 높이 = 그 조각 x 범위의 줄 4점 띠 ∪ 조각 안 글자 박스. 글자 박스는 띠 위아래로
                    // 실제 줄 높이 × 0.5까지만 — 축 정렬 줄 박스를 글자 수로 나눈 근사 박스(기울어진 줄에서 글자마다 두 줄
                    // 높이)가 다시 키우지 않게 하되, 줄 박스보다 큰 손글씨는 덮음 (dev5_s53 사업주 전화 오탐·손글씨 유출)
                    let (bt, bb) = line_band(&line.poly, cx0, cx1);
                    let (top, bot) = if cw > 0.0 {
                        let ext = 0.5 * true_h(&line.poly);
                        let (mut t, mut b) = (bt, bb);
                        for c in bs.iter().filter(|c| {
                            let x = (c[0] + c[2]) / 2.0;
                            x >= cx0 && x <= cx1
                        }) {
                            t = t.min(c[1].max(bt - ext));
                            b = b.max(c[3].min(bb + ext));
                        }
                        (t, b)
                    } else {
                        (bt.min(seg[1]), bb.max(seg[3]))
                    };
                    let seg = [cx0, seg[1], cx1, seg[3]];
                    let h = (bot - top).max(4.0);
                    let mut r = [
                        seg[0] - o.pad_x_h * h,
                        top - o.pad_y_h * h,
                        seg[2] + o.pad_x_h * h,
                        bot + o.pad_y_h * h,
                    ];
                    let cy = (top + bot) / 2.0;
                    for (j, q) in lines.iter().enumerate() {
                        if j == li || q[2] <= r[0] || q[0] >= r[2] || q[3] - q[1] > 3.0 * h {
                            continue;
                        }
                        // 조각 모드: 이웃 줄도 이 조각 x 범위의 4점 띠로 (기울어진 이웃 줄의 축 정렬 박스는 위아래로
                        // 커서 여백을 너무 일찍 자르거나 덜 자름)
                        let (qt, qb) = if cw > 0.0 {
                            line_band(&page.lines[j].poly, r[0].max(q[0]), r[2].min(q[2]))
                        } else {
                            (q[1], q[3])
                        };
                        let qc = (qt + qb) / 2.0;
                        if qc > cy + 0.5 * h {
                            r[3] = r[3].min(qt.max(bot));
                        } else if qc < cy - 0.5 * h {
                            r[1] = r[1].max(qb.min(top));
                        }
                    }
                    items.push((di, li, r, h));
                }
            }
        }
    }
    // 같은 줄 가까운 사각형 합치기
    items.sort_by(|a, b| a.1.cmp(&b.1).then(a.2[0].total_cmp(&b.2[0])));
    let mut out: Vec<(usize, usize, [f32; 4], f32)> = Vec::new();
    for it in items {
        // 조각으로 나눴으면(split_h > 0) 같은 탐지의 조각끼리는 합치지 않고(원래 붙어 있음 — 합치면 기울어진 줄에서 다시
        // 두 줄 높이), 다른 탐지끼리는 높이가 5% 넘게 커지지 않을 때만 합침
        let union_h = |a: [f32; 4], b: [f32; 4]| a[3].max(b[3]) - a[1].min(b[1]);
        if let Some(last) = out.last_mut()
            && last.1 == it.1
            && it.2[0] - last.2[2] <= o.merge_gap_h * last.3.max(it.3)
            && (o.split_h <= 0.0
                || (last.0 != it.0
                    && union_h(last.2, it.2)
                        <= 1.05 * (last.2[3] - last.2[1]).max(it.2[3] - it.2[1])))
        {
            let (a, b) = (last.2, it.2);
            last.2 = [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ];
            last.0 = last.0.min(it.0);
            last.3 = last.3.max(it.3);
            continue;
        }
        out.push(it);
    }
    out.into_iter().map(|(d, _, r, _)| (d, r)).collect()
}

/// 구멍 메우기 (ISSUE-003·010): 같은 OCR 줄에 속한 사각형들의 x 범위를 합친 "줄 띠" 사각형.
/// 사각형이 줄에 속함 = 가로로 줄과 겹치고, 세로 중심이 그 x 범위의 줄 띠(윗변~아랫변) 안. 높이 = 그 x 범위의 줄 박스 윗변~아랫변
/// (자기 줄 박스만 쓰므로 이웃 줄 쪽으로 더 넓히지 않음). 원래 사각형은 그대로 두고 이 사각형을 더한다.
/// `gap_h` > 0이면 줄 높이 × `gap_h` 이하로 떨어진 사각형끼리만 합친다 — 줄 전체를 합치면 값 사이의
/// 다른 칸(사업주 전화 등)까지 덮어 오탐 (개발용 세트 4 → 9).
/// `max_line_h` > 0이면 줄 높이(왼변 길이)가 이 픽셀 값을 넘는 줄은 건너뛴다 — 대각선 워터마크 "사본"이 높이 508px 줄로
/// 읽혀 그 띠에 걸친 사각형이 656×753px 하나로 합쳐졌다 (AI Hub 견본 a2_00026)
pub fn line_fill_rects(
    page: &OcrPage,
    rects: &[[f32; 4]],
    gap_h: f32,
    split_h: f32,
    max_line_h: f32,
) -> Vec<[f32; 4]> {
    line_fill_joined(page, rects, gap_h, split_h, max_line_h, 1)
}

/// [`line_fill_rects`]와 같되, 사각형을 `min_join`개 이상 이은 줄 띠만 낸다. 2면 사각형 사이 구멍을 메우는 띠만 남고
/// 사각형 하나를 줄 높이로 다시 덮는 띠는 생기지 않는다 (탐지 박스는 이미 줄 높이 전체다)
/// 글자 폭의 어림값 (한글 한 글자 = 1): 숫자·로마자·문장 부호는 한글보다 좁다
fn char_weight(c: char) -> f32 {
    match c {
        c if c.is_whitespace() => 0.35,
        '0'..='9' => 0.55,
        'a'..='z' => 0.5,
        'A'..='Z' => 0.65,
        '-' | '(' | ')' | '[' | ']' | '/' | '*' => 0.35,
        '.' | ',' | ':' | ';' | '\'' | '"' | '·' | '!' | '|' => 0.28,
        c if c.is_ascii() => 0.55,
        _ => 1.0,
    }
}

/// OCR이 줄 폭을 글자 수로 똑같이 나눈 글자 박스를 글자 폭 어림값에 맞춰 다시 나눈다 (팩 `[mask] tidy`).
///
/// OCR은 글자 위치 수와 글자 수가 다르면 줄 폭을 글자 수로 똑같이 나눈다. "신한은행110-674-951689"처럼 한글 키와
/// 숫자 값이 한 줄이면 숫자가 한글보다 좁아서 값의 시작이 실제보다 왼쪽으로 잡히고, 사각형이 키의 마지막 글자를
/// 덮는다 (채점 30쪽 2차: 계좌 37건·전화 15건이 "너무 넓게"). 똑같이 나뉜 줄만 고치고, OCR이 글자마다 위치를 준 줄은 그대로 둔다
pub fn reweight_char_boxes(page: &mut OcrPage) {
    for l in &mut page.lines {
        let cs: Vec<char> = l.text.chars().collect();
        let n = l.char_boxes.len();
        if n < 3 || cs.len() != n {
            continue;
        }
        let w0 = l.char_boxes[0][2] - l.char_boxes[0][0];
        let equal = l.char_boxes.windows(2).all(|p| {
            ((p[1][2] - p[1][0]) - w0).abs() <= 1.0 && (p[1][0] - p[0][2]).abs() <= 1.0
        });
        if !equal || w0 <= 0.0 {
            continue;
        }
        let ws: Vec<f32> = cs.iter().map(|c| char_weight(*c)).collect();
        let total: f32 = ws.iter().sum();
        let (x0, x1) = (l.char_boxes[0][0], l.char_boxes[n - 1][2]);
        let mut acc = 0.0;
        for (b, w) in l.char_boxes.iter_mut().zip(&ws) {
            b[0] = x0 + (x1 - x0) * acc / total;
            acc += w;
            b[2] = x0 + (x1 - x0) * acc / total;
        }
    }
}

pub fn line_fill_joined(
    page: &OcrPage,
    rects: &[[f32; 4]],
    gap_h: f32,
    split_h: f32,
    max_line_h: f32,
    min_join: usize,
) -> Vec<[f32; 4]> {
    let mut out = Vec::new();
    for line in &page.lines {
        if max_line_h > 0.0 && true_h(&line.poly) > max_line_h {
            continue;
        }
        let lr = rect_of(&line.poly);
        let lh = (lr[3] - lr[1]).max(4.0);
        // 줄에 속함: 사각형 x 범위에서 잰 실제 줄 띠(윗변~아랫변) 안에 사각형 세로 중심 — 축 정렬 박스로 보면
        // 기울어진 줄(D2·D3)의 박스가 위아래로 커서 아랫줄 사각형이 붙고 윗줄 사업주 전화를 덮음 (개발용 세트 오탐)
        let mut xs: Vec<(f32, f32)> = rects
            .iter()
            .filter(|r| {
                if r[2] <= lr[0] || r[0] >= lr[2] {
                    return false;
                }
                let (top, bot) = line_band(&line.poly, r[0].max(lr[0]), r[2].min(lr[2]));
                let cy = (r[1] + r[3]) / 2.0;
                cy >= top && cy <= bot
            })
            .map(|r| (r[0], r[2]))
            .collect();
        xs.sort_by(|a, b| a.0.total_cmp(&b.0));
        // (왼쪽, 오른쪽, 이은 사각형 수)
        let mut cur: Option<(f32, f32, usize)> = None;
        // 기울어진 긴 줄은 조각마다 그 x 범위의 줄 띠 (split_h > 0)
        let cw = split_h * true_h(&line.poly);
        let mut push = |(x0, x1, n): (f32, f32, usize)| {
            if n < min_join {
                return;
            }
            for (a, b) in chunks(x0, x1, cw) {
                let (top, bot) = line_band(&line.poly, a, b);
                out.push([a, top, b, bot]);
            }
        };
        for (a, b) in xs {
            cur = match cur {
                Some((c0, c1, n)) if gap_h <= 0.0 || a - c1 <= gap_h * lh => {
                    Some((c0, c1.max(b), n + 1))
                }
                Some(c) => {
                    push(c);
                    Some((a, b, 1))
                }
                None => Some((a, b, 1)),
            };
        }
        if let Some(c) = cur {
            push(c);
        }
    }
    out
}

/// 여백: 위아래 높이의 8%(OCR 박스는 이미 글자보다 위아래로 넓다), 좌우 높이의 30%
/// (CTC로 얻은 글자 박스는 양 끝 글자가 실제보다 좁게 잡힌다 — 개발용 세트 확인, 유출 방지 우선)
fn pad(r: [f32; 4]) -> [f32; 4] {
    let h = r[3] - r[1];
    let pv = (h * 0.08).max(3.0);
    let ph = (h * 0.3).max(4.0);
    [r[0] - ph, r[1] - pv, r[2] + ph, r[3] + pv]
}

/// 사각형들을 검게 칠한다
pub fn fill(img: &mut RgbImage, rects: &[[f32; 4]]) {
    let (w, h) = img.dimensions();
    for r in rects {
        let x0 = r[0].max(0.0) as u32;
        let y0 = r[1].max(0.0) as u32;
        let x1 = (r[2].ceil().max(0.0) as u32).min(w);
        let y1 = (r[3].ceil().max(0.0) as u32).min(h);
        for y in y0..y1 {
            for x in x0..x1 {
                img.put_pixel(x, y, image::Rgb([0, 0, 0]));
            }
        }
    }
}

/// 쪽 이미지들만으로 새 PDF (dpi 기준 크기). 원본 PDF 객체를 하나도 쓰지 않는다
pub fn image_pdf(pages: &[RgbImage], dpi: f32) -> Result<Vec<u8>, MaskError> {
    let settings = SerializeSettings {
        xmp_metadata: false,
        ..SerializeSettings::default()
    };
    let mut doc = Document::new_with(settings);
    let k = 72.0 / dpi;
    for img in pages {
        let (w, h) = img.dimensions();
        let ps = PageSettings::from_wh(w as f32 * k, h as f32 * k)
            .ok_or_else(|| MaskError::Pdf("쪽 크기".into()))?;
        let mut page = doc.start_page_with(ps);
        let mut s = page.surface();
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for p in img.pixels() {
            rgba.extend_from_slice(&[p.0[0], p.0[1], p.0[2], 255]);
        }
        let image = Image::from_rgba8(rgba, w, h);
        let size = Size::from_wh(w as f32 * k, h as f32 * k)
            .ok_or_else(|| MaskError::Pdf("크기".into()))?;
        s.push_transform(&Transform::from_translate(0.0, 0.0));
        s.draw_image(image, size);
        s.pop();
        s.finish();
        page.finish();
    }
    doc.finish().map_err(|e| MaskError::Pdf(e.to_string()))
}

/// pdfium 연결: `PDFIUM_DYNAMIC_LIB_PATH` → `<root>/vendor/pdfium/bin`
pub fn bind_pdfium(root: &Path) -> Result<Pdfium, MaskError> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::var_os("PDFIUM_DYNAMIC_LIB_PATH") {
        dirs.push(PathBuf::from(d));
    }
    dirs.push(root.join("vendor/pdfium/bin"));
    for d in dirs {
        let lib = Pdfium::pdfium_platform_library_name_at_path(&d);
        if let Ok(b) = Pdfium::bind_to_library(&lib) {
            return Ok(Pdfium::new(b));
        }
    }
    Err(MaskError::NoPdfium)
}

/// PDF 한 쪽: 래스터 이미지(dpi) + 텍스트 레이어 줄(픽셀 좌표, 글자 박스)
pub struct PdfPageData {
    pub image: RgbImage,
    pub text: OcrPage,
}

/// PDF 읽기 → 쪽마다 래스터 + 텍스트 레이어 (D0 경로)
pub fn read_pdf(pdfium: &Pdfium, bytes: &[u8], dpi: f32) -> Result<Vec<PdfPageData>, MaskError> {
    let doc = pdfium
        .load_pdf_from_byte_slice(bytes, None)
        .map_err(|e| MaskError::Pdf(e.to_string()))?;
    let scale = dpi / 72.0;
    let mut out = Vec::new();
    for page in doc.pages().iter() {
        let w_pt = page.width().value;
        let h_pt = page.height().value;
        let img = page
            .render_with_config(
                &PdfRenderConfig::new().set_target_width((w_pt * scale).round() as i32),
            )
            .map_err(|e| MaskError::Pdf(e.to_string()))?
            .as_image()
            .map_err(|e| MaskError::Pdf(e.to_string()))?
            .to_rgb8();
        let tp = page.text().map_err(|e| MaskError::Pdf(e.to_string()))?;
        // 글자 → 줄 (기준선 y가 비슷하고 x가 이어지는 글자)
        let mut chars: Vec<(char, [f32; 4])> = Vec::new();
        for ch in tp.chars().iter() {
            let Some(c) = ch.unicode_char() else { continue };
            if c == '\r' || c == '\n' || ch.is_generated().unwrap_or(false) {
                continue;
            }
            let Ok(r) = ch.loose_bounds() else { continue };
            chars.push((
                c,
                [
                    r.left().value * scale,
                    (h_pt - r.top().value) * scale,
                    r.right().value * scale,
                    (h_pt - r.bottom().value) * scale,
                ],
            ));
        }
        let mut lines: Vec<OcrLine> = Vec::new();
        let mut cur: Vec<(char, [f32; 4])> = Vec::new();
        let flush = |cur: &mut Vec<(char, [f32; 4])>, lines: &mut Vec<OcrLine>| {
            while cur.last().is_some_and(|x| x.0.is_whitespace()) {
                cur.pop();
            }
            if cur.is_empty() {
                return;
            }
            let r = cur
                .iter()
                .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, (_, b)| {
                    [
                        a[0].min(b[0]),
                        a[1].min(b[1]),
                        a[2].max(b[2]),
                        a[3].max(b[3]),
                    ]
                });
            lines.push(OcrLine {
                text: cur.iter().map(|x| x.0).collect(),
                confidence: 1.0,
                poly: [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]],
                char_boxes: cur.iter().map(|x| x.1).collect(),
            });
            cur.clear();
        };
        for (c, b) in chars {
            let new_line = cur.last().is_some_and(|(_, p)| {
                let h = (p[3] - p[1]).max(4.0);
                ((p[1] + p[3]) / 2.0 - (b[1] + b[3]) / 2.0).abs() > 0.5 * h
                    || b[0] < p[0] - h
                    || b[0] > p[2] + 3.0 * h
            });
            if new_line {
                flush(&mut cur, &mut lines);
            }
            if cur.is_empty() && c.is_whitespace() {
                continue;
            }
            cur.push((c, b));
        }
        flush(&mut cur, &mut lines);
        let (w, h) = img.dimensions();
        out.push(PdfPageData {
            image: img,
            text: OcrPage {
                width: w,
                height: h,
                replaced: Vec::new(),
                lines,
            },
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    fn ocr_line(text: &str, x: f32, y: f32, h: f32) -> OcrLine {
        let n = text.chars().count();
        OcrLine {
            text: text.into(),
            confidence: 1.0,
            poly: [
                [x, y],
                [x + 20.0 * n as f32, y],
                [x + 20.0 * n as f32, y + h],
                [x, y + h],
            ],
            char_boxes: (0..n)
                .map(|i| [x + 20.0 * i as f32, y, x + 20.0 * (i + 1) as f32, y + h])
                .collect(),
        }
    }

    #[test]
    fn line_fill_joins_rects_on_the_same_line_only() {
        let page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![
                ocr_line("가나다라마바사아", 100.0, 100.0, 20.0),
                ocr_line("다른줄", 100.0, 140.0, 20.0),
                ocr_line("옆칸", 500.0, 100.0, 20.0),
            ],
        };
        // 같은 줄의 두 사각형(사이 구멍) + 아랫줄 사각형 + 같은 행 다른 OCR 줄(x 500~)의 사각형
        let rects = [
            [120.0, 104.0, 160.0, 116.0],
            [200.0, 102.0, 240.0, 118.0],
            [110.0, 142.0, 150.0, 158.0],
            [510.0, 104.0, 540.0, 116.0],
        ];
        let r = line_fill_rects(&page, &rects, 0.0, 0.0, 0.0);
        assert_eq!(r.len(), 3, "{r:?}");
        // 첫 줄: x 120~240을 줄 높이 전체(100~120)로
        assert_eq!(r[0], [120.0, 100.0, 240.0, 120.0]);
        // 옆칸 줄은 따로 (x 범위가 첫 줄과 합쳐지지 않음)
        assert_eq!(r[2], [510.0, 100.0, 540.0, 120.0]);
        // 기울어진 줄: 축 정렬 박스는 크지만 띠 밖 사각형은 붙지 않음 (왼쪽 y 100~120 → 오른쪽 y 140~160)
        let tilted = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![OcrLine {
                text: "가나다".into(),
                confidence: 1.0,
                poly: [
                    [100.0, 100.0],
                    [500.0, 140.0],
                    [500.0, 160.0],
                    [100.0, 120.0],
                ],
                char_boxes: vec![],
            }],
        };
        // 왼쪽 끝 아래(y 135, 띠 100~124 밖)는 안 붙고, 띠 안(y 110)은 붙음
        assert!(
            line_fill_rects(&tilted, &[[110.0, 130.0, 140.0, 140.0]], 0.0, 0.0, 0.0).is_empty()
        );
        assert_eq!(
            line_fill_rects(&tilted, &[[110.0, 105.0, 140.0, 115.0]], 0.0, 0.0, 0.0).len(),
            1
        );
        // 간격 제한: 두 사각형 사이 40px > 1.0 × 20 → 따로
        let r = line_fill_rects(&page, &rects, 1.0, 0.0, 0.0);
        assert_eq!(r.len(), 4, "{r:?}");
        assert_eq!(r[0], [120.0, 100.0, 160.0, 120.0]);
    }

    #[test]
    fn line_fill_skips_lines_taller_than_limit() {
        // 보통 줄(높이 20) 하나와 대각선 워터마크처럼 큰 줄(왼변 약 216px) 하나
        let mut page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![ocr_line("가나다라마바사아", 100.0, 300.0, 20.0)],
        };
        page.lines.push(OcrLine {
            text: "사본".into(),
            confidence: 0.99,
            poly: [
                [100.0, 300.0],
                [400.0, 180.0],
                [480.0, 380.0],
                [180.0, 500.0],
            ],
            char_boxes: vec![],
        });
        // 보통 줄의 값 사각형 + 아래쪽 다른 칸 사각형 (둘 다 워터마크 띠 안)
        let rects = [[120.0, 302.0, 200.0, 318.0], [200.0, 400.0, 300.0, 420.0]];
        // 제한 없음: 워터마크 줄이 두 사각형을 큰 사각형 하나로 합침
        let all = line_fill_rects(&page, &rects, 0.0, 0.0, 0.0);
        assert!(all.iter().any(|r| r[3] - r[1] > 100.0), "{all:?}");
        // 높이 60px 넘는 줄은 건너뜀: 보통 줄의 줄 메움만 남음
        let r = line_fill_rects(&page, &rects, 0.0, 0.0, 60.0);
        assert_eq!(r, vec![[120.0, 300.0, 200.0, 320.0]]);
    }

    #[test]
    fn tilt_split_keeps_box_height_and_covers_all_chars() {
        use pii_core::{CharOffset, Detector, Label};
        // 40글자 줄이 오른쪽으로 갈수록 0.06씩 올라감 (800px에서 48px), 줄 높이 20
        let n = 40;
        let y_at = |x: f32| 300.0 - 0.06 * (x - 100.0);
        let line = OcrLine {
            text: "가".repeat(n),
            confidence: 1.0,
            poly: [
                [100.0, y_at(100.0)],
                [900.0, y_at(900.0)],
                [900.0, y_at(900.0) + 20.0],
                [100.0, y_at(100.0) + 20.0],
            ],
            char_boxes: (0..n)
                .map(|i| {
                    let x = 100.0 + 20.0 * i as f32;
                    [x, y_at(x + 20.0), x + 20.0, y_at(x) + 20.0]
                })
                .collect(),
        };
        let page = OcrPage {
            width: 1000,
            height: 600,
            replaced: Vec::new(),
            lines: vec![line.clone()],
        };
        let pt = page_text(&page);
        let det = Detection {
            label: Label::Address,
            start: CharOffset(0),
            end: CharOffset(n),
            detector: Detector::Rule,
        };
        let mut o = BoxOptions {
            pad_x_h: 0.3,
            pad_y_h: 0.3,
            merge_gap_h: 0.5,
            split_h: 0.0,
        };
        let whole = detection_boxes(&pt, &page, std::slice::from_ref(&det), &o);
        assert!(whole.iter().any(|(_, r)| r[3] - r[1] > 70.0), "{whole:?}");
        o.split_h = 4.0;
        let split = detection_boxes(&pt, &page, &[det], &o);
        assert!(split.len() > 1);
        for (_, r) in &split {
            assert!(r[3] - r[1] < 40.0, "{r:?}");
        }
        // 안전: 글자 박스마다 중심이 어느 조각 안에 있고, 조각이 그 글자 높이를 다 덮음
        for b in &line.char_boxes {
            let cx = (b[0] + b[2]) / 2.0;
            assert!(
                split
                    .iter()
                    .any(|(_, r)| r[0] <= cx && cx <= r[2] && r[1] <= b[1] && b[3] <= r[3]),
                "{b:?}"
            );
        }
        // 줄 메움도 조각으로
        let fill = line_fill_rects(&page, &[[100.0, 250.0, 900.0, 320.0]], 0.0, 4.0, 0.0);
        assert!(
            fill.len() > 1 && fill.iter().all(|r| r[3] - r[1] < 30.0),
            "{fill:?}"
        );
    }

    #[test]
    fn detection_boxes_cover_line_band_clip_neighbors_and_merge() {
        use pii_core::{CharOffset, Detector, Label};
        // 줄 높이 20: 위 줄(y 60~80), 값 줄(y 100~120), 바로 아래 겹치는 줄(y 115~135)
        let page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![
                ocr_line("가나다라마바", 100.0, 60.0, 20.0),
                ocr_line("성명 홍길동 김철", 100.0, 100.0, 20.0),
                ocr_line("아래줄글자들입니다요", 100.0, 115.0, 20.0),
            ],
        };
        let pt = page_text(&page);
        let pos = |s: &str| {
            pt.text
                .find(s)
                .map(|b| pt.text[..b].chars().count())
                .unwrap_or(0)
        };
        let det = |s: &str| Detection {
            label: Label::Name,
            start: CharOffset(pos(s)),
            end: CharOffset(pos(s) + s.chars().count()),
            detector: Detector::Rule,
        };
        let o = BoxOptions {
            pad_x_h: 0.2,
            pad_y_h: 0.3,
            merge_gap_h: 1.0,
            split_h: 0.0,
        };
        let r = detection_boxes(&pt, &page, &[det("홍길동"), det("김철")], &o);
        // 두 값은 같은 줄·간격 1글자(20px ≤ 1.0h) → 하나로 합침, 앞 탐지 번호
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!(r[0].0, 0);
        let b = r[0].1;
        // 좌우: "홍"(x 160) − 0.2h, "철"(x 280) + 0.2h
        assert!(
            (b[0] - 156.0).abs() < 1e-3 && (b[2] - 284.0).abs() < 1e-3,
            "{b:?}"
        );
        // 위: 위 줄은 멀어(중심 70 < 110 − 10) 그 줄 아랫변 80에서 멈추지만 여백(100 − 6 = 94)이 더 아래라 94
        assert!((b[1] - 94.0).abs() < 1e-3, "{b:?}");
        // 아래: 겹치는 아랫줄(중심 125 > 110 + 10) → 자기 줄 아랫변 120에서 멈춤
        assert!((b[3] - 120.0).abs() < 1e-3, "{b:?}");
        // 간격 기준을 줄이면 따로
        let o = BoxOptions {
            merge_gap_h: 0.5,
            ..o
        };
        assert_eq!(
            detection_boxes(&pt, &page, &[det("홍길동"), det("김철")], &o).len(),
            2
        );
    }

    use super::*;
    use krilla::action::{Action, LinkAction};
    use krilla::annotation::{Annotation, LinkAnnotation, Target};
    use krilla::destination::XyzDestination;
    use krilla::embed::{AssociationKind, EmbeddedFile};
    use krilla::geom::{Point, Rect};
    use krilla::metadata::Metadata;
    use krilla::outline::{Outline, OutlineNode};

    fn root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// 문서 정보·주석·책갈피·첨부를 모두 넣은 원본 PDF (합성, 가짜 값)
    fn rich_pdf() -> Vec<u8> {
        let mut doc = Document::new();
        doc.set_metadata(
            Metadata::new()
                .title("SECRET-TITLE-홍길동".into())
                .authors(vec!["SECRET-AUTHOR".into()]),
        );
        let mut ol = Outline::new();
        ol.push_child(OutlineNode::new(
            "SECRET-BOOKMARK".into(),
            XyzDestination::new(0, Point::from_xy(0.0, 0.0)),
        ));
        doc.set_outline(ol);
        doc.embed_file(EmbeddedFile {
            path: "SECRET-ATTACH.txt".into(),
            mime_type: None,
            description: None,
            association_kind: AssociationKind::Supplement,
            data: b"900101-1234568".to_vec().into(),
            modification_date: None,
            compress: Some(false),
            location: None,
        });
        let mut page = doc.start_page_with(PageSettings::from_wh(200.0, 200.0).unwrap());
        page.add_annotation(Annotation::new_link(
            LinkAnnotation::new(
                Rect::from_xywh(10.0, 10.0, 50.0, 20.0).unwrap(),
                Target::Action(Action::Link(LinkAction::new(
                    "https://secret.example".into(),
                ))),
            ),
            None,
        ));
        page.finish();
        doc.finish().unwrap()
    }

    #[test]
    fn masked_pdf_drops_metadata_annotations_outline_attachments_and_text() {
        let pdfium = bind_pdfium(&root()).unwrap();
        let src = rich_pdf();
        let s = String::from_utf8_lossy(&src);
        assert!(s.contains("/Annots") && s.contains("/Outlines") && s.contains("/EmbeddedFiles"));
        // 마스킹 경로: 래스터 → 새 이미지 PDF
        let pages = read_pdf(&pdfium, &src, 72.0).unwrap();
        let out = image_pdf(
            &pages.into_iter().map(|p| p.image).collect::<Vec<_>>(),
            72.0,
        )
        .unwrap();
        let o = String::from_utf8_lossy(&out);
        for key in [
            "/Annots",
            "/Outlines",
            "/EmbeddedFiles",
            "/AcroForm",
            "/Metadata",
            "SECRET",
            "/Title",
            "/Author",
        ] {
            assert!(!o.contains(key), "결과 PDF에 {key} 남음");
        }
        let doc = pdfium.load_pdf_from_byte_slice(&out, None).unwrap();
        assert_eq!(doc.attachments().len(), 0);
        for page in doc.pages().iter() {
            assert_eq!(page.annotations().len(), 0);
            assert!(
                page.text().unwrap().all().trim().is_empty(),
                "텍스트 레이어 남음"
            );
        }
    }

    #[test]
    fn detections_map_to_char_boxes_per_line() {
        let line = |t: &str, y: f32| {
            let n = t.chars().count();
            OcrLine {
                text: t.into(),
                confidence: 1.0,
                poly: [
                    [0.0, y],
                    [10.0 * n as f32, y],
                    [10.0 * n as f32, y + 10.0],
                    [0.0, y + 10.0],
                ],
                char_boxes: (0..n)
                    .map(|i| [10.0 * i as f32, y, 10.0 * (i + 1) as f32, y + 10.0])
                    .collect(),
            }
        };
        let page = OcrPage {
            width: 100,
            height: 100,
            replaced: Vec::new(),
            lines: vec![line("가나다", 0.0), line("라마", 30.0)],
        };
        let pt = page_text(&page);
        assert_eq!(pt.text, "가나다\n라마");
        let d = Detection {
            label: pii_core::Label::Name,
            start: pii_core::CharOffset(1),
            end: pii_core::CharOffset(6),
            detector: pii_core::Detector::Rule,
        };
        let r = detection_rects(&pt, &[d]);
        assert_eq!(r.len(), 2);
    }
}
