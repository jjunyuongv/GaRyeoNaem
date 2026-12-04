//! 서명란 탐지 (PLAN.md 9단계): OCR 줄에서 앵커 문구 → 소속 판별 → 앵커 주변 영역 + 근처 붉은색 덩어리
//!
//! - 소속: 같은 줄 앵커 왼쪽 → 앵커 위 `lines_above`줄 안에서 가장 가까운 키워드. 못 찾으면 unknown (정책상 가림)
//! - 영역: 글자 높이 h(OCR 박스 높이 × 0.6) 기준 왼쪽 4h·오른쪽 2.5h·앵커 중심에서 위아래 1.8h (서명·도장이 앵커 글자와 이름을 덮는 위치)
//! - 붉은색: 영역을 3h 넓힌 범위 안의 붉은 픽셀 덩어리(도장·지장)를 영역에 합친다 — 먼 곳의 붉은색(워터마크 등)은 무시

use image::RgbImage;
use ocr::{OcrLine, OcrPage};
use pii_core::Label;
use rulepack::{KeyLabel, SignatureDef};

pub mod fit;
pub mod grid;
pub mod ink;
pub mod joint;
pub mod tidy;
pub mod tight;
pub mod unread;

/// 서명란 영역
#[derive(Debug, Clone)]
pub struct SignRegion {
    /// worker / employer / guardian / unknown
    pub owner: String,
    pub rect: [f32; 4],
    /// 앵커가 있는 OCR 줄의 박스 (서명 줄 — 영역을 적힌 범위로 줄일 때 씀)
    pub line: [f32; 4],
}

fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn line_rect(poly: &[[f32; 2]; 4]) -> [f32; 4] {
    let xs = poly.iter().map(|p| p[0]);
    let ys = poly.iter().map(|p| p[1]);
    [
        xs.clone().fold(f32::MAX, f32::min),
        ys.clone().fold(f32::MAX, f32::min),
        xs.fold(f32::MIN, f32::max),
        ys.fold(f32::MIN, f32::max),
    ]
}

fn owner_in(text: &str, def: &SignatureDef) -> Option<&'static str> {
    // 가장 오른쪽(앵커에 가까운) 키워드, 공백 무시 ("대 표 자")
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let mut best: Option<(usize, &'static str)> = None;
    for (kws, name) in [
        (&def.worker, "worker"),
        (&def.employer, "employer"),
        (&def.guardian, "guardian"),
    ] {
        for k in kws {
            if let Some(i) = text.rfind(k.as_str())
                && best.is_none_or(|(j, _)| i > j)
            {
                best = Some((i, name));
            }
        }
    }
    best.map(|(_, n)| n)
}

/// 붉은 픽셀 (도장·지장 인주색)
fn is_red(p: &image::Rgb<u8>) -> bool {
    let [r, g, b] = p.0;
    let (r, g, b) = (f32::from(r), f32::from(g), f32::from(b));
    r > 110.0 && r > g * 1.45 && r > b * 1.35
}

/// 범위 안 붉은 픽셀 덩어리(3px 격자 연결 성분) 중 `touch`와 겹치는 것들의 경계
fn red_bounds(img: &RgbImage, area: [f32; 4], touch: [f32; 4]) -> Option<[f32; 4]> {
    let (w, h) = img.dimensions();
    let step = 3u32;
    let x0 = area[0].max(0.0) as u32;
    let y0 = area[1].max(0.0) as u32;
    let x1 = (area[2].max(0.0) as u32).min(w);
    let y1 = (area[3].max(0.0) as u32).min(h);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (gw, gh) = (((x1 - x0) / step) as usize, ((y1 - y0) / step) as usize);
    let mut grid = vec![false; gw * gh];
    for gy in 0..gh {
        for gx in 0..gw {
            grid[gy * gw + gx] =
                is_red(img.get_pixel(x0 + gx as u32 * step, y0 + gy as u32 * step));
        }
    }
    let mut seen = vec![false; gw * gh];
    let mut out: Option<[f32; 4]> = None;
    for start in 0..gw * gh {
        if !grid[start] || seen[start] {
            continue;
        }
        // 연결 성분 (8방향, 한 칸 건너뛰기 허용 — 도장 테두리 끊김)
        let mut stack = vec![start];
        seen[start] = true;
        let mut n = 0;
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        while let Some(c) = stack.pop() {
            n += 1;
            let (cx, cy) = ((c % gw) as i64, (c / gw) as i64);
            let px = (x0 + cx as u32 * step) as f32;
            let py = (y0 + cy as u32 * step) as f32;
            b = union(b, [px, py, px + step as f32, py + step as f32]);
            for dy in -2i64..=2 {
                for dx in -2i64..=2 {
                    let (nx, ny) = (cx + dx, cy + dy);
                    if nx < 0 || ny < 0 || nx >= gw as i64 || ny >= gh as i64 {
                        continue;
                    }
                    let k = ny as usize * gw + nx as usize;
                    if grid[k] && !seen[k] {
                        seen[k] = true;
                        stack.push(k);
                    }
                }
            }
        }
        let overlaps = b[0] < touch[2] && touch[0] < b[2] && b[1] < touch[3] && touch[1] < b[3];
        if n >= 6 && overlaps {
            out = Some(out.map_or(b, |a| union(a, b)));
        }
    }
    out
}

/// 쪽 하나의 서명란 영역. 팩 `anchor_in_original`이면 앵커를 지금 줄과 재인식 전 원래 줄(`OcrPage::replaced`) 둘 다에서 찾는다
/// (하나라도 있으면 인정 — 재인식이 앵커 글자를 다르게 읽는 경우, ISSUE-010)
pub fn detect(page: &OcrPage, img: Option<&RgbImage>, def: &SignatureDef) -> Vec<SignRegion> {
    detect_in(page, img, def, None)
}

/// [`detect`]와 같되, 표의 칸막이 선(`grid`)이 있으면 서명 줄이 아닌 것을 거른다 (팩 `[mask] cells`):
/// - 칸 이름만 있고 바로 옆에 칸막이 선이 있는 줄("성명", "대표자")은 표의 이름 칸이다 — 대체 앵커로 삼지 않는다
/// - 괄호 없는 앵커("서명", "signature")가 문장 가운데에 있으면 안내문이다 ("자필로 서명해 주시기 바랍니다")
pub fn detect_in(
    page: &OcrPage,
    img: Option<&RgbImage>,
    def: &SignatureDef,
    grid: Option<&grid::Grid>,
) -> Vec<SignRegion> {
    if page.replaced.is_empty() || !def.anchor_in_original {
        return detect_lines(&page.lines, img, def, grid);
    }
    let all: Vec<OcrLine> = page.lines.iter().chain(&page.replaced).cloned().collect();
    detect_lines(&all, img, def, grid)
}

/// 잘못 읽힌 앵커로 보는 줄의 글자 수 한도 (공백 제외, 괄호 포함)
const BROKEN_ANCHOR_MAX: usize = 8;
/// 잘못 읽힌 앵커는 이 신뢰도 미만이거나
const BROKEN_ANCHOR_CONF: f32 = 0.96;
/// 줄 박스가 보통 줄 높이의 이 배수보다 높다 (서명 획이 글자 위아래로 나와 있다)
const BROKEN_ANCHOR_TALL: f32 = 1.3;
/// 잘못 읽힌 앵커 줄의 최소 폭 (보통 줄 높이 배수): "(서명 또는 인)"은 일곱 글자 폭이다. 전화 칸의 "( )"는 좁다
const BROKEN_ANCHOR_MIN_W: f32 = 3.0;

/// 서명이 "(서명 또는 인)" 위에 겹쳐 쓰여 잘못 읽힌 앵커인가 (팩 `broken_anchor`): "(서인)", "(서정인)", "(서)", "()".
/// `flat` = 줄의 공백 아닌 글자, `size` = 줄 박스의 (폭, 높이). 줄 전체가 괄호 하나이고, 안의 글이 "서"로 시작하거나
/// 비어 있어야 한다. "인"으로 끝나는 것만으로는 보지 않는다 — "(신청인)"·"(본인)"·"(직 인)"은 인쇄된 덧말이다.
/// 또렷하게 읽힌 보통 높이의 줄("(서울)")은 인쇄 글자다
fn is_broken_anchor(flat: &[(usize, char)], confidence: f32, size: (f32, f32), median_h: f32) -> bool {
    let (width, height) = size;
    if width < BROKEN_ANCHOR_MIN_W * median_h {
        return false;
    }
    if flat.len() < 2 || flat.len() > BROKEN_ANCHOR_MAX || !matches!(flat[0].1, '(' | '（') {
        return false;
    }
    let inner: Vec<char> = flat[1..]
        .iter()
        .map(|x| x.1)
        .filter(|c| !matches!(c, ')' | '）'))
        .collect();
    if flat[1..flat.len() - 1].iter().any(|x| matches!(x.1, '(' | '（' | ')' | '）')) {
        return false;
    }
    let shape = inner.is_empty() || inner[0] == '서';
    shape && (confidence < BROKEN_ANCHOR_CONF || height > BROKEN_ANCHOR_TALL * median_h)
}

/// 괄호 없는 앵커 뒤에 이보다 많은 글자가 이어지면 문장 속 낱말로 본다
const BARE_ANCHOR_TAIL: usize = 2;
/// 칸 이름 줄 끝에서 이 거리(줄 높이 배수) 안에 칸막이 선이 있으면 표의 이름 칸으로 본다
const LABEL_CELL_WALL_H: f32 = 3.0;

fn detect_lines(
    lines: &[OcrLine],
    img: Option<&RgbImage>,
    def: &SignatureDef,
    grid: Option<&grid::Grid>,
) -> Vec<SignRegion> {
    let rects: Vec<[f32; 4]> = lines.iter().map(|l| line_rect(&l.poly)).collect();
    // 쪽의 보통 줄 높이 (중앙값) — 손글씨·도장과 붙어 큰 박스가 된 줄 때문에 영역이 커지지 않게 상한
    let mut heights: Vec<f32> = rects
        .iter()
        .map(|r| r[3] - r[1])
        .filter(|h| *h > 0.0)
        .collect();
    heights.sort_by(f32::total_cmp);
    let median_h = heights.get(heights.len() / 2).copied().unwrap_or(30.0);
    // 가장 아래 날짜 줄 (숫자 + 년·월·일, 짧은 줄)의 y 중심
    let date_y = lines
        .iter()
        .zip(&rects)
        .filter(|(l, _)| {
            let t = l.text.trim();
            t.chars().count() <= 20
                && t.contains('년')
                && t.contains('월')
                && t.contains('일')
                && t.chars().any(|c| c.is_ascii_digit())
        })
        .map(|(_, r)| (r[1] + r[3]) / 2.0)
        .fold(None, |a: Option<f32>, y| Some(a.map_or(y, |a| a.max(y))));
    let mut out = Vec::new();
    for (li, line) in lines.iter().enumerate() {
        let chars: Vec<char> = line.text.chars().collect();
        // 앵커 위치 (공백 무시)
        let flat: Vec<(usize, char)> = chars
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.is_whitespace())
            .map(|(i, c)| (i, *c))
            .collect();
        let mut anchor: Option<(usize, usize)> = None;
        for a in &def.anchors {
            let av: Vec<char> = a.chars().filter(|c| !c.is_whitespace()).collect();
            if av.is_empty() || flat.len() < av.len() {
                continue;
            }
            // 괄호 없는 앵커는 줄 머리, 여는 괄호 바로 뒤, 줄 끝 가까이에 있을 때만 (문장 속 "서명해 주시기"는 아님)
            let bare = grid.is_some() && !a.contains(['(', ')', '（', '）', '【', '】']);
            let placed = |k: usize| {
                !bare
                    || k == 0
                    || matches!(flat[k - 1].1, '(' | '（')
                    || flat.len() - (k + av.len()) <= BARE_ANCHOR_TAIL
            };
            if let Some(k) = (0..=flat.len() - av.len()).rev().find(|&k| {
                flat[k..k + av.len()]
                    .iter()
                    .map(|x| x.1)
                    .eq(av.iter().copied())
                    && placed(k)
            }) {
                anchor = Some((flat[k].0, flat[k + av.len() - 1].0 + 1));
                break;
            }
        }
        // 서명이 겹쳐 쓰여 잘못 읽힌 앵커 (팩 broken_anchor): 줄 전체를 앵커로 삼는다
        let broken = anchor.is_none() && def.broken_anchor && {
            let r = rects[li];
            is_broken_anchor(&flat, line.confidence, (r[2] - r[0], r[3] - r[1]), median_h)
        };
        let anchor = anchor.or_else(|| broken.then(|| (flat[0].0, flat[flat.len() - 1].0 + 1)));
        // 앵커를 못 찾았지만 서명 줄 모양(이름 키로 시작: "성명:"·"근로자:"·"친권자(후견인)" 등)이면
        // 줄 끝을 앵커로 삼는다 — 도장·서명이 "(서명)"을 덮어 OCR이 못 읽은 경우 (ISSUE-004, 개발용 세트 확인)
        // 서명란은 계약일 줄("2025년 11월 27일") 아래에 온다 → 날짜 줄 아래 줄에만 대체 앵커 (제목·인적사항 줄 제외)
        let below_date = date_y.is_none_or(|dy| (rects[li][1] + rects[li][3]) / 2.0 > dy);
        let anchor = anchor.or_else(|| {
            if !below_date {
                return None;
            }
            let core: String = flat.iter().map(|x| x.1).collect();
            let key = def.sign_line_keys.iter().find_map(|k| {
                let k: String = k.chars().filter(|c| !c.is_whitespace()).collect();
                core.starts_with(&k).then_some(k)
            })?;
            // 칸 이름만 있고 바로 옆에 칸막이 선이 있으면 표의 이름 칸이다 (값과 서명은 다른 칸에 있다)
            let r = rects[li];
            let key_only = core.trim_end_matches(is_key_sep).chars().count() == key.chars().count();
            let label_cell = key_only
                && grid.is_some_and(|g| {
                    let reach = LABEL_CELL_WALL_H * (r[3] - r[1]);
                    !g.walls(r[2], r[2] + reach, (r[1] + r[3]) / 2.0).is_empty()
                });
            (!label_cell && !chars.is_empty()).then(|| (chars.len() - 1, chars.len()))
        });
        let Some((s, e)) = anchor else { continue };
        let ab = line.char_boxes
            [s.min(line.char_boxes.len().saturating_sub(1))..e.min(line.char_boxes.len())]
            .iter()
            .copied()
            .reduce(union)
            .unwrap_or(rects[li]);
        // OCR 검출 박스는 글자보다 위아래로 넓다(언클립) → 글자 높이 ≈ 박스 높이 × 0.6
        let h = ((ab[3] - ab[1]) * 0.6).clamp(8.0, median_h * 0.9);
        // 소속: 같은 줄 왼쪽 → 위 줄들 (가까운 순)
        let left: String = chars[..s].iter().collect();
        let mut owner = owner_in(&left, def);
        if owner.is_none() {
            let cy = (ab[1] + ab[3]) / 2.0;
            let mut above: Vec<(f32, usize)> = rects
                .iter()
                .enumerate()
                .filter(|(j, r)| *j != li && (r[1] + r[3]) / 2.0 < cy - h * 0.3)
                .map(|(j, r)| (cy - (r[1] + r[3]) / 2.0, j))
                .filter(|(d, _)| *d < median_h * 1.6 * def.lines_above as f32)
                .collect();
            above.sort_by(|a, b| a.0.total_cmp(&b.0));
            owner = above
                .iter()
                .find_map(|(_, j)| owner_in(&lines[*j].text, def));
        }
        let cy = (ab[1] + ab[3]) / 2.0;
        // 서명란 블록: 같은 줄 ':' 뒤(이름 칸 시작)부터 앵커 오른쪽까지 — 긴 이름 위에 그린 서명도 덮음
        let value_start = chars[..s]
            .iter()
            .rposition(|c| matches!(c, ':' | '：'))
            .and_then(|i| line.char_boxes.get(i + 1))
            .map_or(ab[0] - 4.0 * h, |b| b[0].min(ab[0] - 4.0 * h));
        let mut rect = [
            value_start - 0.5 * h,
            cy - 1.8 * h,
            ab[2] + 2.5 * h,
            cy + 1.8 * h,
        ];
        // 잘못 읽힌 앵커는 서명이 그 줄 위에 있다: 줄 박스만 (왼쪽으로 넓히면 "신청인"과 윗줄 날짜까지 덮는다)
        if broken {
            let r = rects[li];
            rect = [r[0] - 0.5 * h, r[1] - 0.3 * h, r[2] + 0.5 * h, r[3] + 0.3 * h];
        }
        if let Some(img) = img {
            let near = [
                rect[0] - 3.0 * h,
                rect[1] - 2.0 * h,
                rect[2] + 3.0 * h,
                rect[3] + 2.0 * h,
            ];
            if let Some(rb) = red_bounds(img, near, rect) {
                rect = union(rect, [rb[0] - 4.0, rb[1] - 4.0, rb[2] + 4.0, rb[3] + 4.0]);
            }
        }
        out.push(SignRegion {
            owner: owner.unwrap_or("unknown").to_string(),
            rect,
            line: rects[li],
        });
    }
    out
}

/// 필드 영역·빈 값 영역 하나 (값 칸의 라벨 — 마스킹 정책 적용·오탐 라벨별 집계용)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FieldRegion {
    pub rect: [f32; 4],
    pub label: Label,
}

/// 양식 키와 값 사이의 구분 글자 (공백·`:`·`：`) — 키 뒤를 건너뛰거나 줄 끝을 다듬을 때 같이 쓴다
fn is_key_sep(c: char) -> bool {
    c.is_whitespace() || matches!(c, ':' | '：')
}

/// 이름 칸을 멈출 첫 위치 (`from` 이후 줄 글자 위치): 멈춤 키가 시작하는 곳, 또는 숫자 7개 이상인
/// 전화번호 모양(숫자와 `-`·`.`·`(`·`)`·`~`, 공백 무시)이 시작하는 곳. 이름에는 숫자가 없다
fn name_stop(chars: &[char], from: usize, stops: &[Vec<char>]) -> Option<usize> {
    let flat: Vec<(usize, char)> = chars
        .iter()
        .enumerate()
        .skip(from)
        .filter(|(_, c)| !c.is_whitespace())
        .map(|(i, c)| (i, *c))
        .collect();
    (0..flat.len()).find_map(|i| {
        let key = stops.iter().any(|k| {
            i + k.len() <= flat.len()
                && flat[i..i + k.len()]
                    .iter()
                    .map(|x| x.1)
                    .eq(k.iter().copied())
        });
        let phone = flat[i].1.is_ascii_digit() && {
            let mut n = 0;
            for (_, c) in &flat[i..] {
                if c.is_ascii_digit() {
                    n += 1;
                } else if !matches!(c, '-' | '.' | '(' | ')' | '~') {
                    break;
                }
            }
            n >= 7
        };
        (key || phone).then_some(flat[i].0)
    })
}

/// 서명 줄 이름 칸 (ISSUE-010): `sign_line_keys`로 시작하는 줄에서 키 뒤(구분자 건너뜀)부터 같은 줄 앵커 앞까지.
/// 앵커가 없거나 값 시작과 너무 가까우면(이름이 안 읽힘) 값 시작부터 줄 높이 × `name_width_h`.
/// 위아래는 줄 박스 ± `name_pad_h` × 높이. 도장·서명에 가려 OCR이 이름 일부만 읽어도 이름 칸 전체를 덮는다 (라벨 NAME)
pub fn sign_name_regions(page: &OcrPage, def: &SignatureDef) -> Vec<FieldRegion> {
    sign_name_regions_in(page, def, None)
}

/// [`sign_name_regions`]와 같되, 표의 칸막이 선(`grid`) 건너의 글이 이름 모양이 아니면 이름 칸으로 보지 않고
/// 이름 칸이 옆 칸 하나를 넘지 않게 한다
pub fn sign_name_regions_in(
    page: &OcrPage,
    def: &SignatureDef,
    grid: Option<&grid::Grid>,
) -> Vec<FieldRegion> {
    if def.name_width_h <= 0.0 {
        return Vec::new();
    }
    let keys: Vec<Vec<char>> = def
        .sign_line_keys
        .iter()
        .map(|k| k.chars().filter(|c| !c.is_whitespace()).collect::<Vec<_>>())
        .filter(|k| !k.is_empty())
        .collect();
    let anchors: Vec<Vec<char>> = def
        .anchors
        .iter()
        .map(|a| a.chars().filter(|c| !c.is_whitespace()).collect::<Vec<_>>())
        .filter(|a| !a.is_empty())
        .collect();
    let stops: Vec<Vec<char>> = def
        .name_stop_keys
        .iter()
        .map(|a| a.chars().filter(|c| !c.is_whitespace()).collect::<Vec<_>>())
        .filter(|a| !a.is_empty())
        .collect();
    let rects: Vec<[f32; 4]> = page.lines.iter().map(|l| line_rect(&l.poly)).collect();
    let mut out = Vec::new();
    for (li, line) in page.lines.iter().enumerate() {
        let chars: Vec<char> = line.text.chars().collect();
        // 공백 뺀 글자와 줄 안 위치
        let flat: Vec<(usize, char)> = chars
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.is_whitespace())
            .map(|(i, c)| (i, *c))
            .collect();
        let starts = |k: &[char], at: usize| {
            at + k.len() <= flat.len()
                && flat[at..at + k.len()]
                    .iter()
                    .map(|x| x.1)
                    .eq(k.iter().copied())
        };
        let Some(k) = keys.iter().filter(|k| starts(k, 0)).max_by_key(|k| k.len()) else {
            continue;
        };
        // 값 시작 (키 뒤 구분자 건너뜀)
        let mut v = flat.get(k.len()).map_or(chars.len(), |x| x.0);
        while v < chars.len() && is_key_sep(chars[v]) {
            v += 1;
        }
        let r = line_rect(&line.poly);
        let h = (r[3] - r[1]).max(4.0);
        let (x0, x1) = if v < chars.len() && v < line.char_boxes.len() {
            let x0 = line.char_boxes[v][0];
            // 값 시작 뒤 첫 앵커의 왼쪽 끝
            let anchor_x = (0..flat.len()).filter(|&i| flat[i].0 >= v).find_map(|i| {
                anchors
                    .iter()
                    .any(|a| starts(a, i))
                    .then(|| line.char_boxes.get(flat[i].0).map(|b| b[0]))
                    .flatten()
            });
            let mut x1 = match anchor_x {
                Some(a) if a - x0 >= h => a,
                _ => x0 + def.name_width_h * h,
            };
            // 같은 줄 오른쪽의 다른 필드(전화번호 모양·멈춤 키)에서 멈춤
            if let Some(p) = name_stop(&chars, v, &stops)
                && let Some(b) = line.char_boxes.get(p)
            {
                x1 = x1.min(b[0]);
            }
            (x0, x1)
        } else {
            // 키만 읽힘: 줄 박스가 도장에 가려 못 읽은 이름 자리까지 덮고 있을 수 있어(글자 박스는 줄을 글자 수로 나눈
            // 근사) 줄 끝은 키 끝이 아님 → 키 폭을 글자 수 × 0.6h로 추정한 곳부터 줄 끝·고정 폭 중 먼 곳까지
            // (개발용 세트 "대표자:"만 읽힌 줄 — 이름이 줄 박스 안에 있었음)
            let x0 = r[0] + k.len() as f32 * 0.6 * h;
            (x0, r[2].max(x0 + def.name_width_h * h))
        };
        // 같은 행 오른쪽 OCR 줄의 다른 필드(전화번호 모양·멈춤 키)에서 멈춤
        let cy = (r[1] + r[3]) / 2.0;
        let mut x1 = x1;
        for (j, o) in rects.iter().enumerate() {
            let ov = (r[3].min(o[3]) - r[1].max(o[1])).max(0.0);
            if j == li || o[0] <= x0 || ov < 0.5 * h.min(o[3] - o[1]) {
                continue;
            }
            let oc: Vec<char> = page.lines[j].text.chars().collect();
            if let Some(p) = name_stop(&oc, 0, &stops) {
                let sx = page.lines[j].char_boxes.get(p).map_or(o[0], |b| b[0]);
                x1 = x1.min(sx);
            }
        }
        if let Some(g) = grid {
            // 키의 마지막 글자 끝
            let kx = flat
                .get(k.len().saturating_sub(1))
                .and_then(|x| line.char_boxes.get(x.0))
                .map_or(x0, |b| b[2]);
            if !g.walls(kx, x1, cy).is_empty() {
                let value: String = chars[v.min(chars.len())..].iter().collect();
                let value = grid::before_paren(&value);
                if !value.is_empty() && !grid::value_like(Label::Name, value, line.confidence) {
                    continue; // 선 건너 옆 칸은 다른 머리글
                }
                x1 = x1.min(g.clip_right(kx, cy, x1));
                // 칸 이름만 있는 줄: 옆 칸에 또렷한 인쇄 글자가 있는데 이름 모양이 아니면 그 칸도 머리글이다
                let header = rects.iter().enumerate().any(|(j, o)| {
                    let (ox, oy) = ((o[0] + o[2]) / 2.0, (o[1] + o[3]) / 2.0);
                    j != li
                        && ox > kx
                        && ox < x1
                        && oy > r[1]
                        && oy < r[3]
                        && !grid::value_like(
                            Label::Name,
                            grid::before_paren(&page.lines[j].text),
                            page.lines[j].confidence,
                        )
                });
                if header {
                    continue;
                }
            }
        }
        if x1 - x0 < 0.3 * h {
            continue; // 이름 칸 없음 (값 자리가 곧바로 다른 필드)
        }
        // 위아래 여유는 가로로 겹치는 이웃 OCR 줄에서 멈춘다 (아랫줄 회사 전화 등을 덮지 않게 — 개발용 세트 오탐).
        // OCR 줄 박스는 위아래로 넉넉해 서로 겹치므로 위·아래는 줄 중심으로 가른다. 높이가 줄의 3배 넘는 줄(잡음)은 무시
        let pad = def.name_pad_h * h;
        let (mut top, mut bottom) = (r[1] - pad, r[3] + pad);
        for (j, o) in rects.iter().enumerate() {
            if j == li || o[2] <= x0 || o[0] >= x1 || o[3] - o[1] > 3.0 * h {
                continue;
            }
            let oc = (o[1] + o[3]) / 2.0;
            if oc > cy + 0.5 * h {
                bottom = bottom.min(o[1].max(r[3]));
            } else if oc < cy - 0.5 * h {
                top = top.max(o[3].min(r[1]));
            }
        }
        out.push(FieldRegion {
            rect: [x0 - 0.3 * h, top, x1, bottom],
            label: Label::Name,
        });
    }
    out
}

/// 양식 키 뒤 값이 비어 읽힌 줄(예: "대표자:" — 손글씨·도장에 가려 OCR이 못 읽음) → 키 오른쪽 칸 영역
pub fn empty_value_regions(page: &OcrPage, def: &SignatureDef) -> Vec<FieldRegion> {
    empty_value_regions_in(page, def, None)
}

/// [`empty_value_regions`]와 같되, 표의 칸막이 선(`grid`)이 있으면 값 칸을 옆 칸 하나로 줄이고
/// 옆 칸이 다른 머리글이면 잡지 않는다
pub fn empty_value_regions_in(
    page: &OcrPage,
    def: &SignatureDef,
    grid: Option<&grid::Grid>,
) -> Vec<FieldRegion> {
    let mut out = Vec::new();
    for line in &page.lines {
        let core: String = line.text.chars().filter(|c| !c.is_whitespace()).collect();
        let core = core.trim_end_matches(is_key_sep);
        // 처음 맞는 키의 라벨 (예전 `any`와 같은 키 순서)
        let hit = def.empty_value_keys.iter().find(|k| {
            let k: String = k.key.chars().filter(|c| !c.is_whitespace()).collect();
            core.ends_with(&k) && core.chars().count() <= k.chars().count() + 6
        });
        if let Some(k) = hit {
            let r = line_rect(&line.poly);
            let h = (r[3] - r[1]) * 0.6;
            let cy = (r[1] + r[3]) / 2.0;
            let mut x1 = r[2] + 9.0 * h;
            if let Some(g) = grid {
                // 네모 글자칸 줄은 필드 영역이 통째로 맡는다
                if g.box_row(r[2], cy, r[2] + BOX_ROW_REACH_H * h).is_some() {
                    continue;
                }
                let table = !g.walls(r[2], x1, cy).is_empty();
                x1 = g.clip_right(r[2], cy, x1);
                // 칸 안에 또렷한 인쇄 글자가 있는데 값의 모양이 아니면 빈 값 칸이 아니라 옆 머리글이다
                let header = page.lines.iter().any(|o| {
                    let q = line_rect(&o.poly);
                    let (ox, oy) = ((q[0] + q[2]) / 2.0, (q[1] + q[3]) / 2.0);
                    ox > r[2] && ox < x1 && oy > r[1] && oy < r[3]
                        && !grid::value_like(k.label, &o.text, o.confidence)
                });
                if table && (header || x1 - r[2] < h) {
                    continue;
                }
            }
            out.push(FieldRegion {
                rect: [r[2], r[1], x1, r[3]],
                label: k.label,
            });
        }
    }
    out
}

/// 양식 키 목록을 공백 뺀 글자열로 (빈 키 제외)
pub(crate) fn prepared_keys(keys: &[KeyLabel]) -> Vec<(Vec<char>, Label)> {
    keys.iter()
        .map(|k| {
            (
                k.key.chars().filter(|c| !c.is_whitespace()).collect(),
                k.label,
            )
        })
        .filter(|(k, _): &(Vec<char>, Label)| !k.is_empty())
        .collect()
}

/// 줄 앞부분(공백 무시 8글자 안)의 양식 키 → (키 끝 다음 글자의 줄 위치, 값 칸 라벨)
///
/// 값이 가장 뒤에서 시작하는 키. 끝이 같으면 더 긴 키의 라벨 (예: "비상연락처" > "연락처") —
/// 가릴 영역은 키 끝으로만 정해지므로, 끝이 같을 때 라벨만 바뀌고 영역은 같다
pub(crate) fn key_hit(chars: &[char], keys: &[(Vec<char>, Label)]) -> Option<(usize, Label)> {
    let core: Vec<(usize, char)> = chars
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.is_whitespace())
        .map(|(i, c)| (i, *c))
        .collect();
    let mut hit: Option<(usize, usize, Label)> = None; // (키 끝 다음 글자의 줄 위치, 키 길이, 값 칸 라벨)
    // 번호 붙은 특약 문장("3. 안전관리자 연락처는 …", "2. 서류 반송 주소: 우편번호 …")에서 키 앞에 다른 한글 낱말이 있으면
    // 양식 키가 아님 — 문장 속 낱말이 필드 영역을 만들어 내선·우편번호를 덮던 오탐 (개발용 세트, ISSUE-010)
    let numbered = core.iter().take_while(|x| x.1.is_ascii_digit()).count();
    let clause = numbered > 0 && core.get(numbered).is_some_and(|x| matches!(x.1, '.' | ')'));
    let hangul_before = |start: usize| {
        core[numbered.min(start)..start]
            .iter()
            .any(|x| ('가'..='힣').contains(&x.1))
    };
    for (k, label) in keys {
        for start in 0..core.len().min(8) {
            if clause && hangul_before(start) {
                continue;
            }
            if start + k.len() <= core.len()
                && core[start..start + k.len()]
                    .iter()
                    .map(|x| x.1)
                    .eq(k.iter().copied())
            {
                let end = core.get(start + k.len()).map_or(chars.len(), |x| x.0);
                if hit.is_none_or(|h| (end, k.len()) > (h.0, h.1)) {
                    hit = Some((end, k.len(), *label));
                }
                break;
            }
        }
    }
    hit.map(|h| (h.0, h.2))
}

/// 글자 박스 묶음 사각형 (`ocr::segment_rects`). `cw` > 0이면 묶음을 x 폭 `cw` 조각으로 나눠 조각마다 그 안
/// (가운데 기준) 글자 박스의 합 — 기울어진 긴 줄에서 묶음 하나가 두 줄 높이가 되지 않게. 모든 글자 박스는 그대로 덮임
pub(crate) fn chunked_rects(boxes: &[[f32; 4]], cw: f32, poly: &[[f32; 2]; 4]) -> Vec<[f32; 4]> {
    let segs = ocr::segment_rects(boxes.iter().copied());
    if cw <= 0.0 {
        return segs;
    }
    let mut out = Vec::new();
    for s in segs {
        let mut parts: std::collections::BTreeMap<i64, [f32; 4]> =
            std::collections::BTreeMap::new();
        for b in boxes {
            let cx = (b[0] + b[2]) / 2.0;
            if cx < s[0] || cx > s[2] {
                continue;
            }
            let k = ((cx - s[0]) / cw).floor() as i64;
            parts
                .entry(k)
                .and_modify(|r| *r = union(*r, *b))
                .or_insert(*b);
        }
        if parts.is_empty() {
            out.push(s);
        }
        // 높이 = 조각 x 범위의 줄 4점 띠 ∪ 글자 박스(띠 위아래 실제 줄 높이 × 0.5까지만) — 글자 박스는 축 정렬 줄 박스를
        // 나눈 근사일 수 있어 그대로 쓰면 기울어진 줄에서 두 줄 높이, 띠만 쓰면 줄 박스보다 큰 손글씨가 나옴
        let ext = 0.5 * (poly[3][0] - poly[0][0]).hypot(poly[3][1] - poly[0][1]);
        out.extend(parts.into_values().map(|r| {
            let (t, b) = band(poly, r[0], r[2]);
            [
                r[0],
                t.min(r[1].max(t - ext)),
                r[2],
                b.max(r[3].min(b + ext)),
            ]
        }));
    }
    out
}

/// 줄 4점의 윗변·아랫변을 x 범위 [x0, x1]에서 본 (가장 위, 가장 아래) — `mask::line_band`와 같은 계산
fn band(poly: &[[f32; 2]; 4], x0: f32, x1: f32) -> (f32, f32) {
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

/// 키 오른쪽으로 네모 글자칸 줄을 찾는 범위 (줄 높이 배수)
const BOX_ROW_REACH_H: f32 = 45.0;

/// 필드 영역 마스킹: 개인정보 양식 키로 시작하는 줄의 값 칸 전체 (OCR이 값을 틀리게 읽어도 칸은 가린다)
///
/// - 키가 줄 앞부분(공백 무시 8글자 안)에 있고 뒤에 값이 이어지면: 키 뒤 글자들의 박스
/// - 키만 있는 줄(표의 키 칸)이면: 같은 행 오른쪽에서 가장 가까운 줄(값 칸) 전체
pub fn field_regions(page: &OcrPage, keys: &[KeyLabel], split_h: f32) -> Vec<FieldRegion> {
    field_regions_in(page, keys, split_h, None)
}

/// [`field_regions`]와 같되, 표의 칸막이 선(`grid`) 건너 옆 칸의 글이 값의 모양이 아니면 값 칸으로 보지 않는다.
/// 표 머리글 줄에서 "성명" 오른쪽의 "기본공제" 같은 다른 머리글을 가리던 과한 마스킹을 막는다
pub fn field_regions_in(
    page: &OcrPage,
    keys: &[KeyLabel],
    split_h: f32,
    grid: Option<&grid::Grid>,
) -> Vec<FieldRegion> {
    field_regions_opts(page, keys, split_h, grid, None)
}

/// 값 칸을 좁게 잡는 설정 (팩 `[fields] strict`)
pub struct FieldOptions<'a> {
    /// 이름이 아닌 글인가 (팩의 이름 거르기 — 공백을 뺀 글을 넘긴다)
    pub not_name: &'a dyn Fn(&str) -> bool,
    /// (OCR 줄 번호, 줄 안 글자 위치)를 탐지가 이미 덮었는가
    pub covered: &'a dyn Fn(usize, usize) -> bool,
    /// 키 옆의 네모 글자칸 줄만 본다 (팩 `[fields] box_keys`)
    pub boxes_only: bool,
}

/// 좁게 잡을 때의 좌우 여백 (글자 박스 높이 배수). 예전 0.3은 키의 마지막 글자를 반쯤 덮었다
const STRICT_PAD: f32 = 0.15;
/// 이름 칸 옆에 한 글자로 적히는 관계·성별 값
const ONE_CHAR_NOT_NAME: &str = "부모자녀남여";
/// 괄호 덧말로 보는 최대 길이 (여는 괄호 뒤 글자 수)
const PAREN_NOTE_MAX: usize = 40;

/// 키 바로 뒤의 괄호 덧말을 건너뛴 값 시작 위치: "대표자(성명) 김영숙" → "김", "소재지(주소) 강원 …"의 키 `주소` 뒤 `)`.
/// 숫자가 둘 이상 든 괄호("(010-…)")는 값이라 건너뛰지 않는다
fn skip_paren_notes(chars: &[char], mut v: usize) -> usize {
    loop {
        while v < chars.len() && is_key_sep(chars[v]) {
            v += 1;
        }
        match chars.get(v) {
            Some(')' | '）') => v += 1,
            Some('(' | '（') => {
                let close = chars[v + 1..]
                    .iter()
                    .take(PAREN_NOTE_MAX)
                    .position(|c| matches!(c, ')' | '）'));
                let Some(n) = close else { return v };
                let inner = &chars[v + 1..v + 1 + n];
                if inner.iter().filter(|c| c.is_ascii_digit()).count() >= 2 {
                    return v;
                }
                v += n + 2;
            }
            _ => return v,
        }
    }
}

/// 값이 끝나는 위치: `v` 뒤에서 다른 양식 키가 시작하는 곳 (없으면 줄 끝). 키 앞 글자는 한글·영문·숫자가 아니어야 한다
/// (낱말 가운데의 같은 글자열은 키가 아님). 키 앞의 공백·번호 기호("⑦ ")는 값에서 뗀다
fn value_end(chars: &[char], v: usize, keys: &[(Vec<char>, Label)]) -> usize {
    let wordy = |c: char| c.is_alphanumeric();
    let starts_key = |p: usize| {
        keys.iter().any(|(k, _)| {
            k.len() >= 2
                && chars[p..]
                    .iter()
                    .filter(|c| !c.is_whitespace())
                    .take(k.len())
                    .copied()
                    .eq(k.iter().copied())
        })
    };
    let mut end = (v + 1..chars.len())
        .find(|&p| !chars[p].is_whitespace() && !wordy(chars[p - 1]) && starts_key(p))
        .unwrap_or(chars.len());
    while end > v && !(wordy(chars[end - 1]) || matches!(chars[end - 1], ')' | '）')) {
        end -= 1;
    }
    end
}

/// 키 옆의 글이 이 라벨의 값일 수 있는가 (좁게 잡을 때). 흐리게 읽힌 글·숫자가 든 글은 값으로 둔다.
/// 이름은 [`grid::value_like`]보다 느슨하게 본다 — 성 검사를 하지 않고, 이름이 아닌 것이 분명할 때만 버린다
fn strict_value_like(label: Label, text: &str, confidence: f32, o: &FieldOptions) -> bool {
    if label == Label::Salary {
        // 또렷한 인쇄 글자인데 숫자도 "원"도 없으면 급여 값이 아니라 옆 칸의 머리글이다
        // (임금대장 "가족수당 | 계산기초사항", "부양가족 수" — 채점 30쪽에서 14건)
        return confidence < grid::PRINTED_CONF
            || text.chars().any(|c| c.is_ascii_digit() || c == '원');
    }
    if label != Label::Name {
        return grid::value_like(label, text, confidence);
    }
    if confidence < grid::PRINTED_CONF || text.chars().filter(char::is_ascii_digit).count() >= 2 {
        return true;
    }
    let core: String = grid::before_paren(text)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if core.is_empty() {
        return true;
    }
    // 한 글자만 읽힌 값은 일부만 읽힌 손글씨 이름이다 (law_forms_s4: "정경철"이 "③성명정"으로 읽힘).
    // 관계·성별 칸의 한 글자 값("부", "모", "남")만 뺀다
    let mut cs = core.chars();
    if let (Some(c), None) = (cs.next(), cs.next()) {
        return !ONE_CHAR_NOT_NAME.contains(c);
    }
    let hangul = core.chars().all(|c| ('가'..='힣').contains(&c));
    // 한글 여섯 자 이상은 이름이 아니라 문장·머리글이다
    !(o.not_name)(&core) && !(hangul && core.chars().count() > 5)
}

/// 번호·날짜·금액 라벨인가 (값에 숫자가 있어야 한다)
fn numeric_label(label: Label) -> bool {
    matches!(
        label,
        Label::Rrn
            | Label::Frn
            | Label::Passport
            | Label::DriverLicense
            | Label::Phone
            | Label::Account
            | Label::BizNo
            | Label::EmpId
            | Label::BirthDate
    )
}

/// 줄의 글자 범위 [a, b)에서 탐지가 덮지 않은 글자 묶음들. 글자·숫자가 없는 묶음(문장 부호만)은 버린다.
/// `need_digit`(또렷한 인쇄 줄의 번호 칸)이면 숫자가 없는 묶음도 버린다 — "연락처 010-…"에서 번호가 탐지로 빠지고
/// 남은 "연락처"는 값이 아니다
fn open_runs(
    li: usize,
    chars: &[char],
    a: usize,
    b: usize,
    need_digit: bool,
    o: &FieldOptions,
) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = a;
    while i < b {
        if (o.covered)(li, i) {
            i += 1;
            continue;
        }
        let s = i;
        while i < b && !(o.covered)(li, i) {
            i += 1;
        }
        // 묶음 앞의 괄호 덧말은 값이 아니다 ("(주소지 전화번호)010-…"에서 번호가 탐지로 빠지고 남은 덧말)
        let e = i.min(chars.len());
        let s = skip_paren_notes(&chars[..e], s).min(e);
        let run = &chars[s..e];
        if run.iter().any(|c| c.is_alphanumeric())
            && (!need_digit || run.iter().any(char::is_ascii_digit))
        {
            out.push((s, i));
        }
    }
    out
}

/// [`field_regions_in`]과 같되, `strict`가 있으면 값 칸을 좁게 잡는다 (팩 `[fields] strict`, 0.3.0):
/// 키 뒤 괄호 덧말을 건너뛰고, 같은 줄의 다음 키에서 멈추고, 값의 모양이 아니면 만들지 않고,
/// 탐지가 이미 덮은 글자는 빼고 남은 글자만 가린다 (값 하나에 사각형 하나)
pub fn field_regions_opts(
    page: &OcrPage,
    keys: &[KeyLabel],
    split_h: f32,
    grid: Option<&grid::Grid>,
    strict: Option<&FieldOptions>,
) -> Vec<FieldRegion> {
    let keys = prepared_keys(keys);
    let rects: Vec<[f32; 4]> = page.lines.iter().map(|l| line_rect(&l.poly)).collect();
    let mut out = Vec::new();
    for (li, line) in page.lines.iter().enumerate() {
        let chars: Vec<char> = line.text.chars().collect();
        let Some((mut v, label)) = key_hit(&chars, &keys) else {
            continue;
        };
        let mut push = |rect: [f32; 4]| out.push(FieldRegion { rect, label });
        while v < chars.len() && is_key_sep(chars[v]) {
            v += 1;
        }
        let mut end = chars.len();
        if strict.is_some() {
            v = skip_paren_notes(&chars, v);
            end = value_end(&chars, v, &keys);
        }
        let pad = if strict.is_some() { STRICT_PAD } else { 0.3 };
        let boxes_only = strict.is_some_and(|o| o.boxes_only);
        // 글자칸 전용 키: 같은 줄에 값이 있으면 넘어간다
        if boxes_only && v < end {
            continue;
        }
        let r = rects[li];
        let h = (r[3] - r[1]).max(4.0);
        // 조각 폭은 실제 글자 높이(줄 왼변) 기준 — 축 정렬 박스 높이는 기울어진 줄에서 부풀어 있음
        let cw = split_h
            * (line.poly[3][0] - line.poly[0][0])
                .hypot(line.poly[3][1] - line.poly[0][1])
                .max(4.0);
        // OCR이 옆 칸의 머리글까지 한 줄로 읽은 경우: 키와 뒤 글 사이에 칸막이 선이 있고 뒤 글이 값의 모양이 아니면 건너뜀
        let across_header = grid.is_some_and(|g| {
            let (Some(kb), Some(vb)) = (
                v.checked_sub(1).and_then(|i| line.char_boxes.get(i)),
                line.char_boxes.get(v),
            ) else {
                return false;
            };
            let value: String = chars[v..].iter().collect();
            let value = grid::before_paren(&value);
            !g.walls(kb[0], vb[0] + 0.2 * h, (r[1] + r[3]) / 2.0).is_empty()
                && !value.is_empty()
                && !grid::value_like(label, value, line.confidence)
        });
        if across_header {
            continue;
        }
        if let (Some(o), true) = (strict, v < end && v < line.char_boxes.len()) {
            // 좁게: 값의 모양이 아니면 건너뛰고, 탐지가 덮지 않은 글자 묶음만 가린다
            let value: String = chars[v..end].iter().collect();
            if !strict_value_like(label, &value, line.confidence, o) {
                continue;
            }
            let need_digit = numeric_label(label) && line.confidence >= grid::PRINTED_CONF;
            for (a, b) in
                open_runs(li, &chars, v, end.min(line.char_boxes.len()), need_digit, o)
            {
                // 남은 묶음 하나하나도 값의 모양이어야 한다 ("주소 (전화번호:010-…"에서 번호가 빠지고 남은 "(전화번호:")
                let run: String = chars[a..b].iter().collect();
                if !strict_value_like(label, &run, line.confidence, o) {
                    continue;
                }
                for b in chunked_rects(&line.char_boxes[a..b], cw, &line.poly) {
                    let bh = (b[3] - b[1]).max(4.0);
                    push([b[0] - pad * bh, b[1], b[2] + pad * bh, b[3]]);
                }
            }
        } else if v < chars.len() && v < line.char_boxes.len() {
            // 같은 줄의 값 — 글자 박스 묶음으로 (기울어진 줄에서 위아래 줄을 덮지 않게, ISSUE-005).
            // 긴 값은 줄 높이 × split_h 폭 조각마다 그 글자 박스만 (dev5_s53 사업주 전화 오탐)
            for b in chunked_rects(&line.char_boxes[v..], cw, &line.poly) {
                let bh = (b[3] - b[1]).max(4.0);
                push([b[0] - 0.3 * bh, b[1], b[2] + 0.3 * bh, b[3]]);
            }
        } else if let Some(row) = grid.and_then(|g| {
            g.box_row(r[2], (r[1] + r[3]) / 2.0, r[2] + BOX_ROW_REACH_H * h)
        }) {
            // 키 옆에 네모 글자칸이 늘어서 있다 (여권 신청서의 성명·주민번호 칸): OCR이 칸마다 한 글자짜리 줄로 읽어
            // 옆 줄 하나만 보면 첫 글자만 가려진다. 칸 안에 읽힌 글자가 있으면 글자칸 줄 전체를 가린다
            // 가리는 범위는 첫 칸부터 마지막으로 읽힌 글자까지 (뒤쪽의 빈 글자칸은 덮지 않는다). 값은 첫 칸부터 적고,
            // 마지막 글자를 못 읽었을 수 있어 오른쪽으로 줄 높이의 1.5배(글자칸 하나쯤)를 더 본다
            let written = rects
                .iter()
                .enumerate()
                .filter(|(j, o)| {
                    let (ox, oy) = ((o[0] + o[2]) / 2.0, (o[1] + o[3]) / 2.0);
                    // 좁게: 글자칸 안의 또렷한 인쇄 글자가 값의 모양이 아니면 옆 칸의 머리글이다
                    // (직장가입자 자격취득 신고서: "외국인등록번호" 옆 칸의 "체류 자격")
                    let valueish = strict.is_none_or(|so| {
                        let l = &page.lines[*j];
                        // 글자칸에는 칸마다 숫자 하나가 따로 읽힌다 ("9", "0") — 숫자가 있으면 값이다
                        l.text.chars().any(|c| c.is_ascii_digit())
                            || strict_value_like(label, &l.text, l.confidence, so)
                    });
                    *j != li && valueish && ox > row[0] && ox < row[2] && oy > row[1] && oy < row[3]
                })
                .map(|(_, o)| *o)
                .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]);
            if let Some(u) = written {
                push([
                    row[0],
                    u[1].max(row[1]),
                    (u[2] + 1.5 * h).min(row[2]),
                    u[3].min(row[3]),
                ]);
            }
        } else if boxes_only {
            // 글자칸을 못 찾았을 때 (칸이 넓거나 점선): 같은 행 오른쪽에 한 글자짜리 줄이 셋 이상 띄엄띄엄 있으면
            // 한 글자씩 적은 값이다 (운전면허 재발급 신청서의 영문 이름 "Y E J I N"). 두 글자 넘는 줄에서 멈춘다
            let cy = (r[1] + r[3]) / 2.0;
            let mut singles: Vec<(usize, [f32; 4])> = rects
                .iter()
                .enumerate()
                .filter(|(j, o)| {
                    *j != li && o[0] >= r[2] && ((o[1] + o[3]) / 2.0 - cy).abs() < 0.6 * h
                })
                .map(|(j, o)| (j, *o))
                .collect();
            singles.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
            let run: Vec<[f32; 4]> = singles
                .iter()
                .take_while(|(j, _)| {
                    page.lines[*j].text.chars().filter(|c| !c.is_whitespace()).count() <= 2
                })
                .filter(|(j, _)| page.lines[*j].text.chars().any(|c| c.is_alphanumeric()))
                .map(|(_, o)| *o)
                .collect();
            if run.len() >= 3 {
                let u = run
                    .iter()
                    .copied()
                    .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
                    .unwrap_or(r);
                push(u);
            }
        } else {
            // 키만 있는 줄 → 같은 행 오른쪽 가장 가까운 줄 (세로 겹침 50% 이상)
            let next = rects
                .iter()
                .enumerate()
                .filter(|(j, o)| {
                    let ov = (r[3].min(o[3]) - r[1].max(o[1])).max(0.0);
                    *j != li && o[0] >= r[2] - 0.5 * h && ov >= 0.5 * h.min(o[3] - o[1])
                })
                .min_by(|a, b| a.1[0].total_cmp(&b.1[0]));
            if let Some((j, o)) = next {
                let other = &page.lines[j];
                let cy = (r[1] + r[3]) / 2.0;
                let header = grid.is_some_and(|g| {
                    !g.walls(r[2] - 0.2 * h, o[0] + 0.2 * h, cy).is_empty()
                        && !grid::value_like(label, &other.text, other.confidence)
                });
                if header {
                    continue;
                }
                if let Some(so) = strict {
                    // 좁게: 칸막이 선이 없어도 값의 모양을 보고, 탐지가 덮지 않은 글자 묶음만 가린다
                    if !strict_value_like(label, &other.text, other.confidence, so) {
                        continue;
                    }
                    let oc: Vec<char> = other.text.chars().collect();
                    // 옆 줄이 다른 키로 시작하면 그 줄은 그 키의 값 줄이다 ("주민등록번호" 옆 "연락처 010-…")
                    if key_hit(&oc, &keys).is_some() {
                        continue;
                    }
                    let n = oc.len().min(other.char_boxes.len());
                    let need_digit = numeric_label(label) && other.confidence >= grid::PRINTED_CONF;
                    for (a, b) in open_runs(j, &oc, 0, n, need_digit, so) {
                        let run: String = oc[a..b].iter().collect();
                        if !strict_value_like(label, &run, other.confidence, so) {
                            continue;
                        }
                        for b in chunked_rects(&other.char_boxes[a..b], cw, &other.poly) {
                            let bh = (b[3] - b[1]).max(4.0);
                            push([b[0] - pad * bh, b[1], b[2] + pad * bh, b[3]]);
                        }
                    }
                    continue;
                }
                let segs = chunked_rects(&page.lines[j].char_boxes, cw, &page.lines[j].poly);
                if segs.is_empty() {
                    push([o[0] - 0.3 * h, o[1], o[2] + 0.3 * h, o[3]]);
                }
                for b in segs {
                    let bh = (b[3] - b[1]).max(4.0);
                    push([b[0] - 0.3 * bh, b[1], b[2] + 0.3 * bh, b[3]]);
                }
            }
        }
    }
    if let Some(o) = strict.filter(|o| !o.boxes_only) {
        mid_line_keys(page, &keys, split_h, o, &mut out);
    }
    out
}

/// 줄 가운데에 나오는 키의 값 (좁게 잡을 때만): "우리은행 1002-…/예금주 LIM SREYNEANG"의 `예금주` 뒤 이름.
/// 줄 앞의 키만 보면 이 값은 앞 키(급여계좌)의 값에 딸린 글자로 남는데, 좁게 잡으면 번호 칸의 숫자 없는 글자는
/// 가리지 않아서 이름이 드러난다 (개발용 세트 dev2_s45 s45_0013 등 예금주 이름 8건)
fn mid_line_keys(
    page: &OcrPage,
    keys: &[(Vec<char>, Label)],
    split_h: f32,
    o: &FieldOptions,
    out: &mut Vec<FieldRegion>,
) {
    for (li, line) in page.lines.iter().enumerate() {
        let chars: Vec<char> = line.text.chars().collect();
        // 줄 앞의 키는 이미 처리했다
        let first = key_hit(&chars, keys).map_or(0, |(v, _)| v);
        let cw = split_h
            * (line.poly[3][0] - line.poly[0][0])
                .hypot(line.poly[3][1] - line.poly[0][1])
                .max(4.0);
        let mut p = first.max(1);
        while p < chars.len() {
            let hit = (!chars[p].is_whitespace() && !chars[p - 1].is_alphanumeric())
                .then(|| {
                    // 이름 키만 본다: 주소·전화 키까지 보면 줄 가운데의 "(전화: 내선 12)", "주소 (우 06234)"처럼
                    // 가리면 안 되는 글을 값으로 잡는다 (개발용 세트 하드네거티브 오탐 0 → 2, 5 → 9)
                    keys.iter()
                        .filter(|(k, label)| k.len() >= 2 && *label == Label::Name)
                        .filter_map(|(k, label)| {
                            // 키 글자를 빈칸을 건너뛰며 맞춘다
                            let (mut i, mut j) = (p, 0);
                            while i < chars.len() && j < k.len() {
                                if chars[i].is_whitespace() {
                                    i += 1;
                                } else if chars[i] == k[j] {
                                    i += 1;
                                    j += 1;
                                } else {
                                    break;
                                }
                            }
                            (j == k.len()).then_some((i, *label))
                        })
                        .max_by_key(|(i, _)| *i)
                })
                .flatten();
            let Some((mut v, label)) = hit else {
                p += 1;
                continue;
            };
            v = skip_paren_notes(&chars, v);
            let end = value_end(&chars, v, keys).min(line.char_boxes.len());
            if v < end {
                let value: String = chars[v..end].iter().collect();
                if strict_value_like(label, &value, line.confidence, o) {
                    let need_digit = numeric_label(label) && line.confidence >= grid::PRINTED_CONF;
                    for (a, b) in open_runs(li, &chars, v, end, need_digit, o) {
                        let run: String = chars[a..b].iter().collect();
                        if !strict_value_like(label, &run, line.confidence, o) {
                            continue;
                        }
                        for b in chunked_rects(&line.char_boxes[a..b], cw, &line.poly) {
                            let bh = (b[3] - b[1]).max(4.0);
                            out.push(FieldRegion {
                                rect: [b[0] - STRICT_PAD * bh, b[1], b[2] + STRICT_PAD * bh, b[3]],
                                label,
                            });
                        }
                    }
                }
            }
            p = v.max(p + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn broken_anchors_are_short_parentheses_read_badly() {
        let flat = |s: &str| -> Vec<(usize, char)> { s.chars().filter(|c| !c.is_whitespace()).enumerate().collect() };
        for t in ["(서인)", "(서정인)", "(서)", "()", "(서임정훈인", "(서부정활인)"] {
            assert!(super::is_broken_anchor(&flat(t), 0.9, (180.0, 50.0), 45.0), "{t}");
        }
        // 또렷하게 읽힌 보통 높이의 줄, 긴 줄, 괄호로 시작하지 않는 줄, 모양이 다른 줄
        assert!(!super::is_broken_anchor(&flat("(서울)"), 0.99, (180.0, 45.0), 45.0));
        assert!(!super::is_broken_anchor(&flat("(서류를 제출하는 사람인)"), 0.8, (400.0, 45.0), 45.0));
        assert!(!super::is_broken_anchor(&flat("서인)"), 0.8, (180.0, 45.0), 45.0));
        assert!(!super::is_broken_anchor(&flat("(제3쪽)"), 0.8, (180.0, 45.0), 45.0));
        // 인쇄된 덧말과 전화 칸의 빈 괄호
        assert!(!super::is_broken_anchor(&flat("(신청인)"), 0.9, (180.0, 60.0), 45.0));
        assert!(!super::is_broken_anchor(&flat("(직 인)"), 0.9, (180.0, 60.0), 45.0));
        assert!(!super::is_broken_anchor(&flat("( )"), 0.8, (70.0, 45.0), 45.0));
        // 높이만 커도 (서명 획이 위아래로 나옴)
        assert!(super::is_broken_anchor(&flat("(서정인)"), 0.99, (220.0, 80.0), 45.0));
    }

    use super::*;
    use ocr::OcrLine;

    fn line(text: &str, y: f32) -> OcrLine {
        let n = text.chars().count();
        OcrLine {
            text: text.into(),
            confidence: 1.0,
            poly: [
                [100.0, y],
                [100.0 + 20.0 * n as f32, y],
                [100.0 + 20.0 * n as f32, y + 20.0],
                [100.0, y + 20.0],
            ],
            char_boxes: (0..n)
                .map(|i| {
                    [
                        100.0 + 20.0 * i as f32,
                        y,
                        120.0 + 20.0 * i as f32,
                        y + 20.0,
                    ]
                })
                .collect(),
        }
    }

    fn kl(key: &str, label: Label) -> KeyLabel {
        KeyLabel {
            key: key.into(),
            label,
        }
    }

    #[test]
    fn strict_fields_skip_notes_stop_at_next_key_and_leave_detected_chars() {
        let keys = [
            kl("성명", Label::Name),
            kl("대표자", Label::Name),
            kl("주민등록번호", Label::Rrn),
        ];
        let not_name = |s: &str| s == "한빛건설";
        let run = |text: &str, covered: &dyn Fn(usize, usize) -> bool| {
            let page = OcrPage {
                width: 1200,
                height: 600,
                replaced: Vec::new(),
                lines: vec![line(text, 100.0)],
            };
            let o = FieldOptions {
                boxes_only: false,
                not_name: &not_name,
                covered,
            };
            field_regions_opts(&page, &keys, 0.0, None, Some(&o))
        };
        let none = |_: usize, _: usize| false;
        // 글자 하나 = 20px, 줄은 x 100에서 시작. 좌우 여백 = 0.15 × 20 = 3
        let x = |i: usize| 100.0 + 20.0 * i as f32;
        // 괄호 덧말을 건너뜀: "대표자(성명) 김영숙" → "김영숙"만 (글자 8~10)
        let r = run("대표자(성명) 김영숙", &none);
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!((r[0].rect[0], r[0].rect[2]), (x(8) - 3.0, x(11) + 3.0));
        // 다음 키에서 멈춤: 이름 칸은 "주민등록번호" 앞까지 (그 키는 줄 앞 8글자 밖이라 이 줄의 키는 `성명`)
        let r = run("성명 홍길동 (서명) 주민등록번호 900101-1234568", &none);
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!((r[0].rect[0], r[0].rect[2]), (x(3) - 3.0, x(11) + 3.0));
        // 키 둘이 줄 앞쪽에 붙어 있으면 뒤쪽 키의 값만 (예전과 같음)
        let r = run("성명 홍길동 주민등록번호 900101-1234568", &none);
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!((r[0].label, r[0].rect[0]), (Label::Rrn, x(14) - 3.0));
        // 탐지가 값을 모두 덮었으면 만들지 않음 (값 하나에 사각형 하나)
        let all = |_: usize, _: usize| true;
        assert!(run("주민등록번호(외국인등록번호) 691018-1225782", &all).is_empty());
        // 탐지가 일부만 덮었으면 남은 글자만: 번호 앞 여섯 자리만 덮임 → 뒤 "-1225782"
        let front = |_: usize, ci: usize| (16..22).contains(&ci);
        let r = run("주민등록번호(외국인등록번호) 691018-1225782", &front);
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!((r[0].rect[0], r[0].rect[2]), (x(22) - 3.0, x(30) + 3.0));
        // 한 글자만 읽힌 이름은 가림 (일부만 읽힌 손글씨), 관계 칸의 한 글자는 아님
        assert_eq!(run("③성명정", &none).len(), 1);
        assert!(run("성명 부", &none).is_empty());
        // 값의 모양이 아니면 만들지 않음: 회사 이름, 숫자 없는 주민등록번호 칸의 인쇄 글
        assert!(run("대표자 한빛건설", &none).is_empty());
        assert!(run("주민등록번호 앞자리", &none).is_empty());
        // 숫자가 든 괄호는 값
        let r = run("성명 (010-1234-5678)", &none);
        assert_eq!(r.len(), 1, "{r:?}");
    }

    #[test]
    fn field_regions_carry_label_of_most_specific_key() {
        let keys = [
            kl("성명", Label::Name),
            kl("연락처", Label::Phone),
            kl("비상연락처", Label::Name),
        ];
        let page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![
                line("연 락 처 : 010", 100.0),
                line("비상연락처 : 가나다", 140.0),
                line("사업체명 : 어딘가", 180.0),
            ],
        };
        let r = field_regions(&page, &keys, 0.0);
        let labels: Vec<Label> = r.iter().map(|x| x.label).collect();
        // 연락처 줄 → PHONE, 비상연락처 줄 → NAME (끝 위치가 같아도 긴 키), 사업체명 줄은 키 아님
        assert!(labels.contains(&Label::Phone) && labels.contains(&Label::Name));
        assert!(r.iter().all(|x| x.rect[1] < 180.0));
        let def = SignatureDef {
            anchors: vec![],
            worker: vec![],
            employer: vec![],
            guardian: vec![],
            lines_above: 3,
            empty_value_keys: vec![kl("대표자", Label::Name)],
            sign_line_keys: vec![],
            name_width_h: 0.0,
            name_pad_h: 0.0,
            name_stop_keys: vec![],
            anchor_in_original: false,
            broken_anchor: false,
            unread_ink: false,
        };
        let page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![
                line("대 표 자 :", 100.0),
                line("대표자 : 가나다라마바사아", 140.0),
            ],
        };
        let r = empty_value_regions(&page, &def);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].label, Label::Name);
    }

    #[test]
    fn field_keys_inside_numbered_clause_sentences_are_ignored() {
        let keys = [kl("연락처", Label::Phone), kl("주소", Label::Address)];
        let page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![
                line("3. 안전관리자 연락처는 사내 내선 1234번이다.", 100.0),
                line("2. 서류 반송 주소: 우편번호 12345", 140.0),
                line("(근로자) 주 소 : 서울", 180.0),
                line("연 락 처 : 010", 220.0),
            ],
        };
        let r = field_regions(&page, &keys, 0.0);
        // 특약 문장 두 줄은 빼고 양식 줄 두 개만
        assert!(r.iter().all(|x| x.rect[1] >= 180.0), "{r:?}");
        assert_eq!(r.iter().filter(|x| x.label == Label::Address).count(), 1);
        assert_eq!(r.iter().filter(|x| x.label == Label::Phone).count(), 1);
    }

    #[test]
    fn anchor_found_in_replaced_original_line() {
        let def = SignatureDef {
            anchors: vec!["(서명)".into()],
            worker: vec!["근로자".into()],
            employer: vec![],
            guardian: vec![],
            lines_above: 3,
            empty_value_keys: vec![],
            sign_line_keys: vec![],
            name_width_h: 0.0,
            name_pad_h: 0.0,
            name_stop_keys: vec![],
            anchor_in_original: false,
            broken_anchor: false,
            unread_ink: false,
        };
        // 재인식이 앵커를 다르게 읽음 → 지금 줄에는 없고 원래 줄에만 있음
        let mut page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![line("근로자 : 홍길동 (서멍)", 100.0)],
        };
        assert!(detect(&page, None, &def).is_empty());
        page.replaced.push(line("근로자 : 홍길동 (서명)", 100.0));
        // 팩 설정이 꺼져 있으면 원래 줄은 보지 않음
        assert!(detect(&page, None, &def).is_empty());
        let def = SignatureDef {
            anchor_in_original: true,
            broken_anchor: false,
            unread_ink: false,
            ..def
        };
        assert_eq!(detect(&page, None, &def).len(), 1);
    }

    #[test]
    fn owner_from_lines_above() {
        let def = SignatureDef {
            anchors: vec!["(서명)".into()],
            worker: vec!["근로자".into()],
            employer: vec!["사업주".into(), "대표자".into()],
            guardian: vec!["친권자".into()],
            lines_above: 3,
            empty_value_keys: vec![],
            sign_line_keys: vec![],
            name_width_h: 0.0,
            name_pad_h: 0.0,
            name_stop_keys: vec![],
            anchor_in_original: false,
            broken_anchor: false,
            unread_ink: false,
        };
        let page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![
                line("(근로자) 주 소 : 어딘가", 100.0),
                line("연 락 처 : 010", 140.0),
                line("성 명 : 홍길동 (서명)", 180.0),
                line("대 표 자 : 김철수 (서명)", 300.0),
            ],
        };
        let r = detect(&page, None, &def);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].owner, "worker");
        assert_eq!(r[1].owner, "employer");
    }

    #[test]
    fn sign_name_regions_cover_name_cell_up_to_anchor_or_fixed_width() {
        let mut def = SignatureDef {
            anchors: vec!["(인)".into(), "(서명)".into()],
            worker: vec![],
            employer: vec![],
            guardian: vec![],
            lines_above: 3,
            empty_value_keys: vec![],
            sign_line_keys: vec!["사용자:".into(), "성명".into(), "대표자".into()],
            name_width_h: 5.0,
            name_pad_h: 0.1,
            name_stop_keys: vec!["전화".into(), "TEL".into()],
            anchor_in_original: false,
            broken_anchor: false,
            unread_ink: false,
        };
        // 글자 폭 20px, 줄 높이 20px (테스트 줄)
        let page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![
                line("사용자:강서          (인)", 100.0), // 이름 일부만 읽힘, 앵커 있음
                line("성 명 : 김", 140.0),                // 앵커 없음 → 고정 폭
                line("주소 : 어딘가", 180.0),             // 서명 줄 아님
                line("대표자:", 220.0),                   // 키만 읽힘
            ],
        };
        let r = sign_name_regions(&page, &def);
        assert_eq!(r.len(), 3);
        // 키만 읽힌 줄: 키 3글자 × 0.6 × 20 = 36px 뒤(136)부터, 줄 끝(180)과 고정 폭(136 + 100) 중 먼 곳까지
        assert!(
            (r[2].rect[0] - (136.0 - 6.0)).abs() < 1e-3,
            "{:?}",
            r[2].rect
        );
        assert!((r[2].rect[2] - 236.0).abs() < 1e-3, "{:?}", r[2].rect);
        assert!(r.iter().all(|x| x.label == Label::Name));
        // 첫 줄: 값 시작("강", 4번째 글자 x=180)부터 앵커 "(" 앞까지
        assert!(
            (r[0].rect[0] - (180.0 - 6.0)).abs() < 1e-3,
            "{:?}",
            r[0].rect
        );
        let anchor_x = 100.0 + 20.0 * 16.0;
        assert!((r[0].rect[2] - anchor_x).abs() < 1e-3, "{:?}", r[0].rect);
        // 둘째 줄: "김"(공백 뺀 4번째 = 줄 6번째 글자 x=220)부터 5 × 20px
        assert!(
            (r[1].rect[2] - (220.0 + 100.0)).abs() < 1e-3,
            "{:?}",
            r[1].rect
        );
        assert!((r[1].rect[1] - (140.0 - 2.0)).abs() < 1e-3);
        // 이웃 줄이 가까우면 위아래 여유가 그 줄 박스에서 멈춤
        def.name_pad_h = 1.0;
        let page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![line("대표자: 가나다", 100.0), line("회사전화 : 02", 125.0)],
        };
        let r = sign_name_regions(&page, &def);
        assert!((r[0].rect[3] - 125.0).abs() < 1e-3, "{:?}", r[0].rect);
        assert!((r[0].rect[1] - 80.0).abs() < 1e-3, "{:?}", r[0].rect);
        def.name_pad_h = 0.1;
        // 박스가 겹치는 아랫줄도 중심으로 아랫줄로 판정 → 자기 줄 박스 밖으로 넓히지 않음 (줄 높이 20, 겹침 5px)
        let page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![line("대표자: 가나다", 100.0), line("회사전화 : 02", 115.0)],
        };
        let r = sign_name_regions(&page, &def);
        assert!((r[0].rect[3] - 120.0).abs() < 1e-3, "{:?}", r[0].rect);
        def.name_pad_h = 0.1;
        // 같은 줄 오른쪽 다른 필드에서 멈춤: 멈춤 키 / 전화번호 모양 / 같은 행 오른쪽 줄
        let page = OcrPage {
            width: 800,
            height: 600,
            replaced: Vec::new(),
            lines: vec![
                line("대표자: 가나다 전화 02", 100.0),
                line("성명: 가나 010-1234-5678", 140.0),
                line("성명: 라마", 180.0),
                line("TEL 02-123-4567", 180.0),
                line("성명: 0212345678", 220.0),
            ],
        };
        // 마지막 줄은 줄 박스를 오른쪽으로 옮김 (같은 행 오른쪽 줄)
        let mut page = page;
        for b in page.lines[3].char_boxes.iter_mut() {
            b[0] += 120.0;
            b[2] += 120.0;
        }
        for p in page.lines[3].poly.iter_mut() {
            p[0] += 120.0;
        }
        let r = sign_name_regions(&page, &def);
        // "대표자: 가나다 전화": "전"은 줄 9번째 글자 → x = 100 + 20 × 9
        assert!((r[0].rect[2] - 280.0).abs() < 1e-3, "{:?}", r[0].rect);
        // "성명: 가나 010-…": "0"은 줄 7번째 글자
        assert!((r[1].rect[2] - 240.0).abs() < 1e-3, "{:?}", r[1].rect);
        // "성명: 라마" + 오른쪽 줄 "TEL …"(x = 220)
        assert!((r[2].rect[2] - 220.0).abs() < 1e-3, "{:?}", r[2].rect);
        // 값이 곧바로 전화번호 → 이름 칸 없음
        assert_eq!(r.len(), 3);
        // 0이면 끔
        def.name_width_h = 0.0;
        assert!(sign_name_regions(&page, &def).is_empty());
    }

    #[test]
    fn table_label_cells_and_instructions_are_not_signature_lines() {
        let def = SignatureDef {
            anchors: vec!["(서명 또는 인)".into(), "서명".into()],
            worker: vec![],
            employer: vec![],
            guardian: vec![],
            lines_above: 3,
            empty_value_keys: vec![],
            sign_line_keys: vec!["성명".into()],
            name_width_h: 0.0,
            name_pad_h: 0.0,
            name_stop_keys: vec![],
            anchor_in_original: false,
            broken_anchor: false,
            unread_ink: false,
        };
        // "성명" 칸 이름(x 100~140) 바로 옆 x=160에 칸막이 선, 아래에 안내문과 진짜 서명 줄
        let mut img = RgbImage::from_pixel(800, 400, image::Rgb([255, 255, 255]));
        for y in 60..160 {
            img.put_pixel(160, y, image::Rgb([0, 0, 0]));
        }
        let page = OcrPage {
            width: 800,
            height: 400,
            replaced: Vec::new(),
            lines: vec![
                line("성명", 100.0),
                line("본인이 자필로 서명해 주시기 바랍니다", 200.0),
                line("홍길동 (서명 또는 인)", 300.0),
            ],
        };
        let grid = grid::Grid::new(&img, 20.0);
        // 칸막이 선을 모르면 세 줄 모두 서명 줄로 잡는다 (예전 동작)
        assert_eq!(detect(&page, None, &def).len(), 3);
        // 선을 알면 표의 이름 칸과 문장 속 "서명"은 뺀다
        let found = detect_in(&page, None, &def, Some(&grid));
        assert_eq!(found.len(), 1);
        assert!(found[0].line[1] >= 300.0);
    }
}
