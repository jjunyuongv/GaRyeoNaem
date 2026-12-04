//! 손글씨 잉크 찾기 (ISSUE-010): OCR이 못 읽거나(줄 없음) 잘못 읽은 손글씨 값을 모델 없이 잉크 덩어리로 찾는다
//!
//! 1. 이진화: 휘도 < `dark_max`를 잉크로
//! 2. 제외: 인쇄 OCR 줄(신뢰도 ≥ `printed_min_conf`, 왼변 높이 ≤ `printed_max_h` × H) 4점 안의 잉크,
//!    가로·세로로 `rule_len_h` × H 이상 이어진 잉크(표 선)와 그 바로 옆 1px, 체크박스 모양 덩어리, 붉은 덩어리(도장)
//! 3. 남은 잉크를 8방향 연결 덩어리로 → 가로 간격 `join_gap_h` × H 이하·세로로 겹치는 덩어리를 한 값으로 묶음
//! 4. 묶음 높이가 `min_size_h`~`max_size_h` × H이고, 개인정보 필드 키 줄의 값 자리
//!    (같은 행 키 오른쪽 `value_width_h` × H 안, 또는 키 줄 바로 아래 `below_h` × H 안 — 사이에 다른 OCR 줄 없음)에
//!    중심이 있으면 묶음 박스 + `pad_h` × H를 가린다 (라벨 = 키 라벨)
//!
//! 5. (`undetected_all_ink`) 키 줄 같은 행 값 자리에 탐지 사각형이 없으면 인쇄 OCR 줄 안 잉크까지 넣은 묶음도 같은 행에서 가림
//! 6. (`unknown_key_max_conf`) 키를 못 읽은 줄(필드 키 줄 바로 아래 같은 키 열의 저신뢰 줄)도 키 줄로 봄 — 값 자리에 탐지가 없을 때만
//!    값 칸 OCR 글자 박스와 잉크를 가림 (라벨 = 위 키 줄 라벨)
//!
//! H = 쪽 표준 줄 높이 (인쇄 OCR 줄 왼변 길이의 중앙값). 기울어진 쪽은 키 줄의 기울기를 따라 행을 판정한다.
//! 잉크 찾기는 사각형을 더하기만 한다 (다른 탐지 결과를 빼지 않음 — 유출 방지 우선)

use image::RgbImage;
use ocr::{OcrLine, OcrPage};
use pii_core::Label;
use rulepack::{InkDef, InkPhoneDef, KeyLabel};

use crate::{FieldRegion, is_key_sep, key_hit, line_rect, prepared_keys};

/// 이보다 픽셀이 적은 덩어리는 잡티로 버림 (묶기 전)
const MIN_PIXELS: usize = 3;

/// 줄 왼변 길이 (기울어진 줄에서도 글자 높이에 가까움)
pub fn left_h(l: &OcrLine) -> f32 {
    let [a, _, _, d] = l.poly;
    ((d[0] - a[0]).powi(2) + (d[1] - a[1]).powi(2)).sqrt()
}

/// 줄 윗변 기울기 (dy/dx)
fn slope(l: &OcrLine) -> f32 {
    let [a, b, _, _] = l.poly;
    if (b[0] - a[0]).abs() < 1.0 {
        0.0
    } else {
        (b[1] - a[1]) / (b[0] - a[0])
    }
}

fn center(l: &OcrLine) -> (f32, f32) {
    let x = l.poly.iter().map(|p| p[0]).sum::<f32>() / 4.0;
    let y = l.poly.iter().map(|p| p[1]).sum::<f32>() / 4.0;
    (x, y)
}

/// 줄 4점에서 왼쪽 끝 ~ x = `vx`까지 (윗변·아랫변을 따라 자름)
fn key_part(q: &[[f32; 2]; 4], vx: f32) -> [[f32; 2]; 4] {
    let at = |a: [f32; 2], b: [f32; 2]| {
        let t = if (b[0] - a[0]).abs() < 1.0 {
            1.0
        } else {
            ((vx - a[0]) / (b[0] - a[0])).clamp(0.0, 1.0)
        };
        [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]
    };
    [q[0], at(q[0], q[1]), at(q[3], q[2]), q[3]]
}

/// 4점 다각형 안 픽셀을 잉크에서 뺀다 (가로 주사선)
pub(crate) fn clear_quad(dark: &mut [bool], w: usize, h: usize, q: &[[f32; 2]; 4]) {
    let ys = q.iter().map(|p| p[1]);
    let y0 = ys.clone().fold(f32::MAX, f32::min).floor().max(0.0) as usize;
    let y1 = (ys.fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(h);
    for y in y0..y1 {
        let yc = y as f32 + 0.5;
        let mut lo = f32::MAX;
        let mut hi = f32::MIN;
        for i in 0..4 {
            let (a, b) = (q[i], q[(i + 1) % 4]);
            if (a[1] <= yc && b[1] > yc) || (b[1] <= yc && a[1] > yc) {
                let x = a[0] + (yc - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
                lo = lo.min(x);
                hi = hi.max(x);
            }
        }
        if lo > hi {
            continue;
        }
        let xa = lo.floor().max(0.0) as usize;
        let xb = (hi.ceil().max(0.0) as usize).min(w);
        if xa < xb {
            dark[y * w + xa..y * w + xb].fill(false);
        }
    }
}

/// 가로·세로로 `len` 이상 이어진 잉크(표 선·밑줄)와 그 양옆 1px를 지운다
pub(crate) fn clear_rules(dark: &mut [bool], w: usize, h: usize, len: usize) {
    let mut kill = vec![false; w * h];
    for y in 0..h {
        let mut x = 0;
        while x < w {
            if !dark[y * w + x] {
                x += 1;
                continue;
            }
            let s = x;
            while x < w && dark[y * w + x] {
                x += 1;
            }
            if x - s >= len {
                for yy in y.saturating_sub(1)..(y + 2).min(h) {
                    kill[yy * w + s..yy * w + x].fill(true);
                }
            }
        }
    }
    for x in 0..w {
        let mut y = 0;
        while y < h {
            if !dark[y * w + x] {
                y += 1;
                continue;
            }
            let s = y;
            while y < h && dark[y * w + x] {
                y += 1;
            }
            if y - s >= len {
                for yy in s..y {
                    for xx in x.saturating_sub(1)..(x + 2).min(w) {
                        kill[yy * w + xx] = true;
                    }
                }
            }
        }
    }
    for (d, k) in dark.iter_mut().zip(&kill) {
        if *k {
            *d = false;
        }
    }
}

/// 잉크 덩어리 하나 (박스는 픽셀 좌표, 끝 포함)
#[derive(Debug, Clone, Copy)]
pub(crate) struct Blob {
    pub(crate) r: [usize; 4],
}

/// 체크박스 모양인가: 정사각형에 가깝고, 네 변 띠(2px)가 70% 이상 잉크, 안쪽은 35% 이하
fn is_checkbox(px: &[(usize, usize)], r: [usize; 4], hh: f32) -> bool {
    let bw = r[2] - r[0] + 1;
    let bh = r[3] - r[1] + 1;
    let (lo, hi) = ((0.4 * hh) as usize, (1.6 * hh) as usize);
    if bw < lo.max(4) || bh < lo.max(4) || bw > hi || bh > hi {
        return false;
    }
    if bw.max(bh) as f32 > 1.3 * bw.min(bh) as f32 {
        return false;
    }
    let mut grid = vec![false; bw * bh];
    for &(x, y) in px {
        grid[(y - r[1]) * bw + (x - r[0])] = true;
    }
    let band = |xs: std::ops::Range<usize>, ys: std::ops::Range<usize>, along_x: bool| {
        // 띠 안에서 "한 줄이라도 잉크인" 위치 비율 (선 방향으로)
        let n = if along_x { xs.len() } else { ys.len() };
        let hit = if along_x {
            xs.filter(|&x| ys.clone().any(|y| grid[y * bw + x])).count()
        } else {
            ys.filter(|&y| xs.clone().any(|x| grid[y * bw + x])).count()
        };
        hit as f32 / n.max(1) as f32
    };
    let t = 2.min(bh);
    let s = 2.min(bw);
    let sides = [
        band(0..bw, 0..t, true),
        band(0..bw, bh - t..bh, true),
        band(0..s, 0..bh, false),
        band(bw - s..bw, 0..bh, false),
    ];
    if sides.iter().any(|v| *v < 0.7) {
        return false;
    }
    let inner = (bw.saturating_sub(8)) * (bh.saturating_sub(8));
    if inner == 0 {
        return true;
    }
    let filled = (4..bh - 4)
        .flat_map(|y| (4..bw - 4).map(move |x| (x, y)))
        .filter(|&(x, y)| grid[y * bw + x])
        .count();
    (filled as f32) / (inner as f32) <= 0.35
}

/// 남은 잉크의 8방향 연결 덩어리 (잡티·체크박스·붉은 덩어리 제외)
pub(crate) fn blobs(img: &RgbImage, dark: &mut [bool], w: usize, h: usize, hh: f32) -> Vec<Blob> {
    let mut out = Vec::new();
    let mut stack = Vec::new();
    let mut px: Vec<(usize, usize)> = Vec::new();
    for start in 0..w * h {
        if !dark[start] {
            continue;
        }
        dark[start] = false;
        stack.clear();
        px.clear();
        stack.push(start);
        let mut r = [usize::MAX, usize::MAX, 0, 0];
        let mut rgb = [0u64; 3];
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            px.push((x, y));
            r = [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)];
            let p = img.get_pixel(x as u32, y as u32).0;
            for c in 0..3 {
                rgb[c] += u64::from(p[c]);
            }
            for yy in y.saturating_sub(1)..(y + 2).min(h) {
                for xx in x.saturating_sub(1)..(x + 2).min(w) {
                    let j = yy * w + xx;
                    if dark[j] {
                        dark[j] = false;
                        stack.push(j);
                    }
                }
            }
        }
        if px.len() < MIN_PIXELS {
            continue;
        }
        let n = px.len() as u64;
        let (cr, cg, cb) = (rgb[0] / n, rgb[1] / n, rgb[2] / n);
        if cr > cg + 60 && cr > cb + 60 {
            continue; // 붉은 덩어리 = 도장·지장 (서명란 탐지가 맡음)
        }
        if is_checkbox(&px, r, hh) {
            continue;
        }
        out.push(Blob { r });
    }
    out
}

/// 가로 간격 `gap` 이하·세로로 겹치는 덩어리를 한 묶음으로 (단일 연결) → 묶음 박스 [x0, y0, x1, y1] (끝 다음 픽셀)
pub(crate) fn join(blobs: &[Blob], gap: f32) -> Vec<[f32; 4]> {
    let n = blobs.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| blobs[i].r[0]);
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    for (k, &i) in order.iter().enumerate() {
        let a = blobs[i].r;
        for &j in &order[k + 1..] {
            let b = blobs[j].r;
            if b[0] as f32 > a[2] as f32 + gap {
                break;
            }
            let y_overlap = a[3].min(b[3]) as i64 - a[1].max(b[1]) as i64;
            if y_overlap >= 0 {
                let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                if ri != rj {
                    parent[ri] = rj;
                }
            }
        }
    }
    let mut groups: std::collections::BTreeMap<usize, [f32; 4]> = std::collections::BTreeMap::new();
    for (i, b) in blobs.iter().enumerate() {
        let root = find(&mut parent, i);
        let r = [
            b.r[0] as f32,
            b.r[1] as f32,
            (b.r[2] + 1) as f32,
            (b.r[3] + 1) as f32,
        ];
        groups
            .entry(root)
            .and_modify(|g| {
                *g = [
                    g[0].min(r[0]),
                    g[1].min(r[1]),
                    g[2].max(r[2]),
                    g[3].max(r[3]),
                ];
            })
            .or_insert(r);
    }
    groups.into_values().collect()
}

/// 쪽 표준 줄 높이: 인쇄 OCR 줄 왼변 길이의 중앙값 (없으면 모든 줄)
pub fn std_line_h(page: &OcrPage, min_conf: f32) -> Option<f32> {
    let mut hs: Vec<f32> = page
        .lines
        .iter()
        .filter(|l| l.confidence >= min_conf)
        .map(left_h)
        .collect();
    if hs.is_empty() {
        hs = page.lines.iter().map(left_h).collect();
    }
    hs.sort_by(f32::total_cmp);
    hs.get(hs.len() / 2).map(|h| h.max(4.0))
}

/// 손글씨 잉크 영역 (모듈 설명 참고). 라벨은 키 라벨 — 마스킹 정책은 호출하는 쪽에서 적용
pub fn ink_regions(
    img: &RgbImage,
    page: &OcrPage,
    keys: &[KeyLabel],
    o: &InkDef,
) -> Vec<FieldRegion> {
    ink_and_phone_regions(img, page, keys, o, None, &[]).0
}

/// 사각형 `r` 중 `rects` 합집합이 덮는 비율 (8 × 8 격자 표본)
fn covered_frac(r: [f32; 4], rects: &[[f32; 4]]) -> f32 {
    if rects.is_empty() {
        return 0.0;
    }
    let n = 8;
    let mut hit = 0;
    for i in 0..n {
        for j in 0..n {
            let x = r[0] + (i as f32 + 0.5) / n as f32 * (r[2] - r[0]);
            let y = r[1] + (j as f32 + 0.5) / n as f32 * (r[3] - r[1]);
            if rects
                .iter()
                .any(|q| x >= q[0] && x <= q[2] && y >= q[1] && y <= q[3])
            {
                hit += 1;
            }
        }
    }
    hit as f32 / (n * n) as f32
}

/// 숫자만 (전각 숫자는 반각으로)
fn digits_of(s: &str) -> String {
    s.chars()
        .filter_map(|c| match c {
            '0'..='9' => Some(c),
            '０'..='９' => char::from_u32(u32::from(c) - u32::from('０') + u32::from('0')),
            _ => None,
        })
        .collect()
}

/// 전화 칸 값을 가릴까: 휴대전화로 읽히면 가림, 확신 있게(신뢰도 ≥ sure_conf) 유선·대표번호로 읽히면 안 가림, 그 밖은 가림
pub fn phone_should_mask(text: &str, conf: f32, p: &InkPhoneDef) -> bool {
    let d = digits_of(text);
    if p.mobile_prefixes.iter().any(|m| d.starts_with(m.as_str())) && d.len() >= p.mobile_min_digits
    {
        return true;
    }
    let safe = conf >= p.sure_conf
        && p.safe_prefixes.iter().any(|s| d.starts_with(s.as_str()))
        && (p.safe_min_digits..=p.safe_max_digits).contains(&d.len());
    !safe
}

/// 전화 키 줄: (줄 번호, 값 시작 글자 위치, 값 끝 글자 위치 — `)` 앞, 없으면 줄 끝). 키는 줄 어디서든 (공백 무시), 줄마다 첫 키
fn phone_hits(page: &OcrPage, keys: &[Vec<char>]) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    for (li, line) in page.lines.iter().enumerate() {
        let chars: Vec<char> = line.text.chars().collect();
        let core: Vec<(usize, char)> = chars
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.is_whitespace())
            .map(|(i, c)| (i, *c))
            .collect();
        let hit = (0..core.len()).find_map(|start| {
            keys.iter()
                .filter(|k| {
                    start + k.len() <= core.len()
                        && core[start..start + k.len()]
                            .iter()
                            .map(|x| x.1)
                            .eq(k.iter().copied())
                })
                .map(|k| core.get(start + k.len()).map_or(chars.len(), |x| x.0))
                .max()
        });
        let Some(mut v) = hit else {
            continue;
        };
        while v < chars.len() && is_key_sep(chars[v]) {
            v += 1;
        }
        let end = chars[v..]
            .iter()
            .position(|c| matches!(c, ')' | '）'))
            .map_or(chars.len(), |p| v + p);
        out.push((li, v, end));
    }
    out
}

/// 글자 박스 묶음 사각형 (좌우 여백 0.3 × 글자 높이 — 필드 영역과 같음)
fn char_rects(line: &OcrLine, a: usize, b: usize) -> Vec<[f32; 4]> {
    let b = b.min(line.char_boxes.len());
    if a >= b {
        return Vec::new();
    }
    ocr::segment_rects(line.char_boxes[a..b].iter().copied())
        .into_iter()
        .map(|s| {
            let sh = (s[3] - s[1]).max(4.0);
            [s[0] - 0.3 * sh, s[1], s[2] + 0.3 * sh, s[3]]
        })
        .collect()
}

/// 잉크 영역 + 손글씨 "전화" 칸 조건부 가림 영역 (`phone`이 있을 때, 라벨 PHONE). 잉크 덩어리는 한 번만 계산
pub fn ink_and_phone_regions(
    img: &RgbImage,
    page: &OcrPage,
    keys: &[KeyLabel],
    o: &InkDef,
    phone: Option<&InkPhoneDef>,
    found: &[[f32; 4]],
) -> (Vec<FieldRegion>, Vec<FieldRegion>) {
    ink_and_phone_regions_in(img, page, keys, o, phone, found, None)
}

/// [`ink_and_phone_regions`]와 같되, 표의 칸막이 선(`grid`)이 있으면 값 자리가 옆 칸을 넘지 않는다
pub fn ink_and_phone_regions_in(
    img: &RgbImage,
    page: &OcrPage,
    keys: &[KeyLabel],
    o: &InkDef,
    phone: Option<&InkPhoneDef>,
    found: &[[f32; 4]],
    grid: Option<&crate::grid::Grid>,
) -> (Vec<FieldRegion>, Vec<FieldRegion>) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let keys = prepared_keys(keys);
    if w == 0 || h == 0 || (keys.is_empty() && phone.is_none()) {
        return (Vec::new(), Vec::new());
    }
    let Some(hh) = std_line_h(page, o.printed_min_conf) else {
        return (Vec::new(), Vec::new());
    };
    // 키 줄 (값 시작 x)
    let mut key_lines = Vec::new();
    for (li, line) in page.lines.iter().enumerate() {
        let chars: Vec<char> = line.text.chars().collect();
        let Some((mut v, label)) = key_hit(&chars, &keys) else {
            continue;
        };
        while v < chars.len() && is_key_sep(chars[v]) {
            v += 1;
        }
        let r = line_rect(&line.poly);
        let vx = if v < chars.len() && v < line.char_boxes.len() {
            line.char_boxes[v][0]
        } else {
            r[2]
        };
        key_lines.push((li, vx, label, None::<usize>));
    }
    // 전화 키 줄 (값 시작 x)
    let phone_keys: Vec<Vec<char>> = phone
        .map(|p| {
            p.keys
                .iter()
                .map(|k| k.chars().filter(|c| !c.is_whitespace()).collect::<Vec<_>>())
                .filter(|k| !k.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let phone_lines: Vec<(usize, usize, usize, f32)> = phone_hits(page, &phone_keys)
        .into_iter()
        .map(|(li, v, end)| {
            let line = &page.lines[li];
            let vx = line
                .char_boxes
                .get(v)
                .map_or(line_rect(&line.poly)[2], |b| b[0]);
            (li, v, end, vx)
        })
        .collect();
    // 키를 못 읽은 줄 (팩 unknown_key_max_conf): 필드 키 줄 바로 아래 같은 키 열의 저신뢰·키 아닌 줄이 그 키 줄 값 자리
    // 앞에서 끝나면 개인정보 키 줄로 봄 — 라벨은 위 키 줄 라벨, 행 기울기도 위 키 줄 (dev5_s53: "사번"을 "APS"로 읽음)
    if o.unknown_key_max_conf > 0.0 {
        let known: Vec<(usize, f32, Label)> = key_lines
            .iter()
            .map(|&(li, vx, l, _)| (li, vx, l))
            .collect();
        for (li, line) in page.lines.iter().enumerate() {
            if line.confidence >= o.unknown_key_max_conf
                || known.iter().any(|k| k.0 == li)
                || phone_lines.iter().any(|p| p.0 == li)
                || line.text.trim().is_empty()
            {
                continue;
            }
            let r = line_rect(&line.poly);
            let (_, cy) = center(line);
            let above = known
                .iter()
                .filter(|&&(kj, kvx, _)| {
                    let kl = &page.lines[kj];
                    let (_, ky) = center(kl);
                    (line_rect(&kl.poly)[0] - r[0]).abs() <= hh
                        && cy - ky > 0.5 * hh
                        && cy - ky <= o.unknown_key_gap_h * hh
                        && r[2] < kvx - 0.5 * hh
                })
                .min_by(|a, b| {
                    let d = |k: usize| cy - center(&page.lines[k]).1;
                    d(a.0).total_cmp(&d(b.0))
                });
            if let Some(&(kj, kvx, label)) = above {
                key_lines.push((li, kvx, label, Some(kj)));
            }
        }
    }
    if key_lines.is_empty() && phone_lines.is_empty() {
        return (Vec::new(), Vec::new());
    }
    // 이진화 → 인쇄 줄·표 선 제거
    let mut dark = vec![false; w * h];
    for (x, y, p) in img.enumerate_pixels() {
        let lum =
            (299 * u32::from(p.0[0]) + 587 * u32::from(p.0[1]) + 114 * u32::from(p.0[2])) / 1000;
        dark[y as usize * w + x as usize] = lum < u32::from(o.dark_max);
    }
    // 인쇄 줄을 지우기 전 잉크 (값을 못 찾은 칸용 — 팩 undetected_all_ink)
    let mut dark_all = o.undetected_all_ink.then(|| dark.clone());
    for l in &page.lines {
        if l.confidence >= o.printed_min_conf && left_h(l) <= o.printed_max_h * hh {
            clear_quad(&mut dark, w, h, &l.poly);
        }
    }
    // 키 줄의 키 부분(줄 왼쪽 끝 ~ 값 시작)은 신뢰도와 관계없이 인쇄 글자 — 띄어 쓴 키("주 소", "대 표 자")가
    // 저신뢰로 읽혀 윗 키 줄의 "바로 아래 줄" 값으로 잡히던 과잉 가림 (개발용 세트 dev_s41). 전화 키 줄도 같음
    let rule_len = (o.rule_len_h * hh).ceil().max(2.0) as usize;
    let sized_groups = |d: &mut Vec<bool>| -> Vec<[f32; 4]> {
        for &(li, vx, _, _) in &key_lines {
            clear_quad(d, w, h, &key_part(&page.lines[li].poly, vx));
        }
        for &(li, _, _, vx) in &phone_lines {
            clear_quad(d, w, h, &key_part(&page.lines[li].poly, vx));
        }
        clear_rules(d, w, h, rule_len);
        join(&blobs(img, d, w, h, hh), o.join_gap_h * hh)
            .into_iter()
            .filter(|g| {
                let gh = g[3] - g[1];
                gh >= o.min_size_h * hh && gh <= o.max_size_h * hh
            })
            .collect()
    };
    let groups = sized_groups(&mut dark);
    let groups_all = dark_all.as_mut().map(sized_groups).unwrap_or_default();
    let mut taken_all = vec![false; groups_all.len()];
    let pad = o.pad_h * hh;
    let mut taken = vec![false; groups.len()];
    // 전화 칸 먼저 (값 자리 잉크를 전화 칸 판정으로 — 다른 키의 "바로 아래 줄"로 잡히지 않게)
    let mut phone_out = Vec::new();
    if let Some(p) = phone {
        for &(li, v, end, vx) in &phone_lines {
            let line = &page.lines[li];
            let (lcx, lcy) = center(line);
            let s = slope(line);
            let half = left_h(line).max(4.0) / 2.0;
            let dy_of = |x: f32, y: f32| y - (lcy + s * (x - lcx));
            let mut x1 = vx + p.width_h * hh;
            if let Some(g) = grid {
                x1 = g.clip_right(vx, lcy, x1);
            }
            if end < line.char_boxes.len() {
                x1 = x1.min(line.char_boxes[end][0]);
            }
            // 값 글: 키 줄의 키 뒤 글, 비었으면 같은 행 오른쪽 가장 가까운 OCR 줄 (`)` 앞까지)
            let chars: Vec<char> = line.text.chars().collect();
            let mut text: String = chars[v.min(chars.len())..end.min(chars.len())]
                .iter()
                .collect();
            let mut conf = line.confidence;
            let mut boxes = char_rects(line, v, end);
            if text.trim().is_empty() {
                let next = page
                    .lines
                    .iter()
                    .enumerate()
                    .filter(|(j, other)| {
                        let or = line_rect(&other.poly);
                        let (ox, oy) = center(other);
                        *j != li
                            && or[0] >= vx - 0.5 * hh
                            && or[0] <= vx + p.width_h * hh
                            && dy_of(ox, oy).abs() <= half
                    })
                    .min_by(|a, b| line_rect(&a.1.poly)[0].total_cmp(&line_rect(&b.1.poly)[0]));
                if let Some((_, nl)) = next {
                    let nc: Vec<char> = nl.text.chars().collect();
                    let ne = nc
                        .iter()
                        .position(|c| matches!(c, ')' | '）'))
                        .unwrap_or(nc.len());
                    text = nc[..ne].iter().collect();
                    conf = nl.confidence;
                    boxes = char_rects(nl, 0, ne);
                    x1 = x1.max(line_rect(&nl.poly)[2].min(vx + p.width_h * hh));
                }
            }
            let ink: Vec<usize> = groups
                .iter()
                .enumerate()
                .filter(|(gi, g)| {
                    let (gx, gy) = ((g[0] + g[2]) / 2.0, (g[1] + g[3]) / 2.0);
                    !taken[*gi]
                        && gx >= vx - pad
                        && gx <= x1
                        && dy_of(gx, gy).abs() <= half + o.row_pad_h * hh
                })
                .map(|(gi, _)| gi)
                .collect();
            let has_value = !digits_of(&text).is_empty() || !ink.is_empty();
            if !has_value || !phone_should_mask(&text, conf, p) {
                // 확신 있는 유선·대표번호(또는 값 없음): 값 자리 잉크도 다른 키 값으로 쓰지 않음
                for gi in ink {
                    taken[gi] = true;
                }
                continue;
            }
            for r in boxes {
                phone_out.push(FieldRegion {
                    rect: r,
                    label: Label::Phone,
                });
            }
            for gi in ink {
                taken[gi] = true;
                let g = groups[gi];
                phone_out.push(FieldRegion {
                    rect: [g[0] - pad, g[1] - pad, g[2] + pad, g[3] + pad],
                    label: Label::Phone,
                });
            }
        }
    }
    let mut out = Vec::new();
    for &(li, vx, label, anchor) in &key_lines {
        let line = &page.lines[li];
        let (lcx, lcy) = center(line);
        // 키를 못 읽은 줄은 위 키 줄의 기울기 (짧은 저신뢰 줄의 4점은 흔들림)
        let s = slope(anchor.map_or(line, |a| &page.lines[a]));
        let half = left_h(line).max(4.0) / 2.0;
        let lr = line_rect(&line.poly);
        let dy_of = |x: f32, y: f32| y - (lcy + s * (x - lcx));
        // 값 자리 오른쪽 끝: 고정 폭, 같은 행 오른쪽의 다른 키 줄에서 멈춤
        let mut x1 = vx + o.value_width_h * hh;
        for &(lj, _, _, _) in &key_lines {
            let other = &page.lines[lj];
            let (ox, oy) = center(other);
            let or = line_rect(&other.poly);
            if lj != li && or[0] > vx + 0.5 * hh && dy_of(ox, oy).abs() <= half {
                x1 = x1.min(or[0]);
            }
        }
        // 표에서는 값 자리가 옆 칸 하나를 넘지 않는다 (세로로 쓴 옆 머리글을 손글씨 값으로 잡지 않게)
        if let Some(g) = grid {
            x1 = g.clip_right(vx, lcy, x1);
        }
        let in_row = |x: f32, y: f32| {
            x >= vx - pad && x <= x1 && dy_of(x, y).abs() <= half + o.row_pad_h * hh
        };
        // 값을 못 찾음 = 그 값(잉크 묶음·OCR 줄)의 절반 이상을 덮는 탐지 사각형 없음 — 행 단위로 보면 손글씨가 큰 이웃 행
        // 값의 탐지 사각형이 이 행에 걸쳐 "찾음"이 됨 (dev5_s53 사번)
        let covered = |r: [f32; 4]| covered_frac(r, found) >= 0.5;
        if anchor.is_some() {
            // 키를 못 읽은 줄: 값 칸 OCR 줄 글자 박스 (필드 영역 대신)
            for (j, other) in page.lines.iter().enumerate() {
                let (ox, oy) = center(other);
                if j != li
                    && !key_lines.iter().any(|k| k.0 == j)
                    && in_row(ox, oy)
                    && !covered(line_rect(&other.poly))
                {
                    out.extend(
                        char_rects(other, 0, other.char_boxes.len())
                            .into_iter()
                            .map(|rect| FieldRegion { rect, label }),
                    );
                }
            }
        }
        if o.undetected_all_ink {
            for (gi, g) in groups_all.iter().enumerate() {
                if !taken_all[gi]
                    && in_row((g[0] + g[2]) / 2.0, (g[1] + g[3]) / 2.0)
                    && !covered(*g)
                {
                    taken_all[gi] = true;
                    out.push(FieldRegion {
                        rect: [g[0] - pad, g[1] - pad, g[2] + pad, g[3] + pad],
                        label,
                    });
                }
            }
        }
        for (gi, g) in groups.iter().enumerate() {
            // 키를 못 읽은 줄은 탐지가 덮지 않은 잉크만
            if taken[gi] || (anchor.is_some() && covered(*g)) {
                continue;
            }
            let (gx, gy) = ((g[0] + g[2]) / 2.0, (g[1] + g[3]) / 2.0);
            if gx > x1 {
                continue;
            }
            let dy = dy_of(gx, gy);
            let same_row = gx >= vx - pad && dy.abs() <= half + o.row_pad_h * hh;
            let below = gx >= lr[0] - 0.5 * hh
                && dy > half
                && dy <= half + o.below_h * hh
                && !page.lines.iter().enumerate().any(|(j, other)| {
                    // 키 줄과 묶음 사이에 다른 OCR 줄이 있으면 바로 아래 줄이 아님
                    let or = line_rect(&other.poly);
                    let (ox, oy) = center(other);
                    let d = dy_of(ox, oy);
                    j != li && or[0] <= gx && gx <= or[2] && d > half && d < dy - 0.5 * hh
                });
            if same_row || below {
                taken[gi] = true;
                out.push(FieldRegion {
                    rect: [g[0] - pad, g[1] - pad, g[2] + pad, g[3] + pad],
                    label,
                });
            }
        }
    }
    (out, phone_out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;
    use pii_core::Label;

    fn opts() -> InkDef {
        InkDef {
            dark_max: 140,
            printed_min_conf: 0.9,
            printed_max_h: 1.5,
            rule_len_h: 3.0,
            min_size_h: 0.4,
            max_size_h: 3.0,
            join_gap_h: 0.8,
            row_pad_h: 0.3,
            value_width_h: 15.0,
            below_h: 1.5,
            pad_h: 0.2,
            undetected_all_ink: false,
            unknown_key_max_conf: 0.0,
            unknown_key_gap_h: 0.0,
        }
    }

    /// 높이 20px 인쇄 줄 (글자 박스는 줄을 글자 수로 나눔)
    fn line(text: &str, x: f32, y: f32, w: f32) -> OcrLine {
        let n = text.chars().count().max(1);
        let cw = w / n as f32;
        OcrLine {
            text: text.into(),
            confidence: 0.99,
            poly: [[x, y], [x + w, y], [x + w, y + 20.0], [x, y + 20.0]],
            char_boxes: (0..n)
                .map(|i| [x + i as f32 * cw, y, x + (i + 1) as f32 * cw, y + 20.0])
                .collect(),
        }
    }

    fn page(lines: Vec<OcrLine>) -> OcrPage {
        OcrPage {
            width: 800,
            height: 400,
            lines,
            replaced: Vec::new(),
        }
    }

    /// 손글씨 대신 잉크 획 (세로 막대 여러 개, 높이 h)
    fn scribble(img: &mut RgbImage, x: u32, y: u32, n: u32, h: u32) {
        for k in 0..n {
            for dy in 0..h {
                for dx in 0..3 {
                    img.put_pixel(x + k * 9 + dx, y + dy, Rgb([30, 60, 170]));
                }
            }
        }
    }

    fn keys() -> Vec<KeyLabel> {
        vec![KeyLabel {
            key: "성명".into(),
            label: Label::Name,
        }]
    }

    #[test]
    fn finds_handwriting_right_of_key_and_below() {
        let mut img = RgbImage::from_pixel(800, 400, Rgb([255, 255, 255]));
        // 키 줄 "성명 :" (OCR이 손글씨 값을 못 읽음) — 줄 안 인쇄 글자도 잉크로 칠함 (제외돼야 함)
        for y in 102..118 {
            for x in 102..158 {
                img.put_pixel(x, y, Rgb([20, 20, 20]));
            }
        }
        scribble(&mut img, 220, 96, 5, 26); // 같은 행 오른쪽 손글씨
        scribble(&mut img, 110, 128, 4, 22); // 바로 아래 줄 손글씨
        scribble(&mut img, 600, 300, 4, 22); // 키와 먼 손글씨 (가리지 않음)
        let p = page(vec![line("성명 :", 100.0, 100.0, 60.0)]);
        let rs = ink_regions(&img, &p, &keys(), &opts());
        assert_eq!(rs.len(), 2, "{rs:?}");
        assert!(rs.iter().all(|r| r.label == Label::Name));
        assert!(
            rs.iter()
                .any(|r| r.rect[0] <= 220.0 && r.rect[2] >= 220.0 + 4.0 * 9.0 + 3.0)
        );
        assert!(rs.iter().any(|r| r.rect[1] <= 128.0 && r.rect[3] >= 150.0));
        // 인쇄 줄 잉크는 결과에 없음 (키 줄 왼쪽 끝 x=100을 덮는 사각형 없음)
        assert!(!rs.iter().any(|r| r.rect[0] < 100.0 && r.rect[3] < 125.0));
    }

    #[test]
    fn ignores_rules_checkboxes_and_rows_with_line_between() {
        let mut img = RgbImage::from_pixel(800, 400, Rgb([255, 255, 255]));
        // 표 가로선 (같은 행 값 자리를 가로지름)
        for x in 330..750 {
            for y in 109..111 {
                img.put_pixel(x, y, Rgb([0, 0, 0]));
            }
        }
        // 체크박스 (같은 행 오른쪽, 18px 정사각형 테두리)
        for i in 0..18 {
            for t in 0..2 {
                img.put_pixel(300 + i, 100 + t, Rgb([0, 0, 0]));
                img.put_pixel(300 + i, 116 + t, Rgb([0, 0, 0]));
                img.put_pixel(300 + t, 100 + i, Rgb([0, 0, 0]));
                img.put_pixel(316 + t, 100 + i, Rgb([0, 0, 0]));
            }
        }
        // 붉은 도장 덩어리 (같은 행 오른쪽)
        for y in 96..124 {
            for x in 400..428 {
                img.put_pixel(x, y, Rgb([200, 30, 30]));
            }
        }
        // 아래 손글씨 — 깊이(below_h 3)로는 바로 아래 줄이지만 키 줄과의 사이에 다른 인쇄 줄이 있음
        scribble(&mut img, 110, 146, 4, 20);
        let p = page(vec![
            line("성명 :", 100.0, 100.0, 60.0),
            line("주의 사항", 100.0, 122.0, 80.0),
        ]);
        let o = InkDef {
            below_h: 3.0,
            ..opts()
        };
        let rs = ink_regions(&img, &p, &keys(), &o);
        assert!(rs.is_empty(), "{rs:?}");
    }

    /// 값 칸 손글씨를 OCR이 확신 있게(0.95) 읽었지만 탐지가 덮지 않으면 인쇄 줄로 지우지 않고 가림, 탐지가 덮으면 그대로
    #[test]
    fn undetected_value_masks_ink_under_confident_ocr_line() {
        let mut img = RgbImage::from_pixel(800, 400, Rgb([255, 255, 255]));
        scribble(&mut img, 220, 100, 5, 20);
        let mut val = line("2025-7094", 216.0, 100.0, 46.0);
        val.confidence = 0.95;
        let p = page(vec![line("성명 :", 100.0, 100.0, 60.0), val]);
        let o = InkDef {
            undetected_all_ink: true,
            ..opts()
        };
        assert!(ink_regions(&img, &p, &keys(), &opts()).is_empty());
        let (rs, _) = ink_and_phone_regions(&img, &p, &keys(), &o, None, &[]);
        assert_eq!(rs.len(), 1, "{rs:?}");
        assert!(rs[0].rect[0] <= 220.0 && rs[0].rect[2] >= 220.0 + 4.0 * 9.0 + 3.0);
        let found = [[216.0, 100.0, 262.0, 120.0]];
        let (rs, _) = ink_and_phone_regions(&img, &p, &keys(), &o, None, &found);
        assert!(rs.is_empty(), "{rs:?}");
    }

    /// 키를 못 읽은 줄 (키 열, 위 키 줄 바로 아래, 저신뢰): 값 칸 OCR 글자와 잉크를 위 키 라벨로 가림.
    /// 값 자리에 탐지가 있거나 신뢰도가 높거나 키 열이 아니면 그대로
    #[test]
    fn unreadable_key_row_below_field_key_masks_value() {
        let mut img = RgbImage::from_pixel(800, 400, Rgb([255, 255, 255]));
        scribble(&mut img, 220, 124, 5, 20);
        let mut bad = line("APS", 100.0, 124.0, 30.0);
        bad.confidence = 0.4;
        let mut val = line("2025-7094", 216.0, 124.0, 46.0);
        val.confidence = 0.95;
        let p = page(vec![
            line("성명 :", 100.0, 100.0, 60.0),
            bad.clone(),
            val.clone(),
        ]);
        let o = InkDef {
            unknown_key_max_conf: 0.6,
            unknown_key_gap_h: 2.5,
            ..opts()
        };
        let (rs, _) = ink_and_phone_regions(&img, &p, &keys(), &o, None, &[]);
        assert!(!rs.is_empty());
        assert!(rs.iter().all(|r| r.label == Label::Name));
        // 값 OCR 글자 박스 전체가 덮임
        assert!(
            rs.iter()
                .any(|r| r.rect[0] <= 216.0 && r.rect[2] >= 262.0 && r.rect[1] <= 124.0)
        );
        // 값 자리에 탐지가 있으면 더하지 않음
        let (rs, _) =
            ink_and_phone_regions(&img, &p, &keys(), &o, None, &[[216.0, 124.0, 262.0, 144.0]]);
        assert!(rs.is_empty(), "{rs:?}");
        // 신뢰도가 높은 줄, 키 열에서 벗어난 줄은 키 줄이 아님
        for (conf, x) in [(0.9, 100.0), (0.4, 150.0)] {
            let mut b = line("APS", x, 124.0, 30.0);
            b.confidence = conf;
            let p = page(vec![line("성명 :", 100.0, 100.0, 60.0), b, val.clone()]);
            let (rs, _) = ink_and_phone_regions(&img, &p, &keys(), &o, None, &[]);
            assert!(rs.is_empty(), "{rs:?}");
        }
    }

    #[test]
    fn low_confidence_key_text_below_is_not_a_value() {
        let mut img = RgbImage::from_pixel(800, 400, Rgb([255, 255, 255]));
        // 아랫줄 "대 표 자" 키 글자 (인쇄, OCR 신뢰도 낮음) — 윗 키 줄 "주 소"의 바로 아래 줄 값이 아님
        scribble(&mut img, 102, 126, 4, 16);
        let mut ks = keys();
        ks.push(KeyLabel {
            key: "주소".into(),
            label: Label::Address,
        });
        ks.push(KeyLabel {
            key: "대표자".into(),
            label: Label::Name,
        });
        let mut low = line("대 표 자", 100.0, 124.0, 36.0);
        low.confidence = 0.5;
        let p = page(vec![line("주 소", 100.0, 100.0, 40.0), low]);
        let rs = ink_regions(&img, &p, &ks, &opts());
        assert!(rs.is_empty(), "{rs:?}");
    }

    fn phone_def() -> InkPhoneDef {
        InkPhoneDef {
            keys: vec!["전화:".into(), "Phone number".into()],
            width_h: 10.0,
            mobile_prefixes: vec!["01".into()],
            mobile_min_digits: 10,
            safe_prefixes: ["02", "03", "04", "05", "06", "15", "16", "18"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            safe_min_digits: 8,
            safe_max_digits: 11,
            sure_conf: 0.9,
        }
    }

    #[test]
    fn phone_decision_mobile_masked_sure_landline_kept_unreadable_masked() {
        let p = phone_def();
        assert!(phone_should_mask("010-1234-5678", 0.5, &p));
        assert!(!phone_should_mask("02-123-4567", 0.95, &p));
        assert!(!phone_should_mask("1588-1234", 0.95, &p));
        assert!(phone_should_mask("02-123-4567", 0.6, &p)); // 저신뢰
        assert!(phone_should_mask("O2-l23-4S67", 0.95, &p)); // 숫자로 못 읽음
        assert!(phone_should_mask("", 0.95, &p)); // 잉크만
        assert!(phone_should_mask("070-1234-5678", 0.95, &p)); // 유선·대표번호 아님
    }

    #[test]
    fn phone_field_masks_unread_ink_and_keeps_sure_landline() {
        let mut img = RgbImage::from_pixel(800, 400, Rgb([255, 255, 255]));
        // 1행: "(전화 :" 뒤 손글씨 (OCR이 못 읽음 — 잉크만)
        scribble(&mut img, 300, 98, 6, 24);
        // 2행: 확신 있게 읽힌 유선 번호 (인쇄)
        let p = page(vec![
            line("사업체명 : 가나 (전화 :", 100.0, 100.0, 180.0),
            line("사업체명 : 다라 (전화 : 02-123-4567)", 100.0, 200.0, 300.0),
            line("(전화 : 010-1234-5678)", 100.0, 300.0, 200.0),
        ]);
        let (ink, phone) = ink_and_phone_regions(&img, &p, &[], &opts(), Some(&phone_def()), &[]);
        assert!(ink.is_empty(), "{ink:?}");
        assert!(phone.iter().all(|r| r.label == Label::Phone));
        // 1행 잉크 가림
        assert!(
            phone
                .iter()
                .any(|r| r.rect[1] < 100.0 && r.rect[0] <= 300.0 && r.rect[2] >= 340.0)
        );
        // 2행(유선, 확신) 안 가림
        assert!(
            !phone
                .iter()
                .any(|r| r.rect[1] >= 190.0 && r.rect[3] <= 230.0)
        );
        // 3행(휴대전화) 값 글자 가림
        assert!(
            phone
                .iter()
                .any(|r| r.rect[1] >= 290.0 && r.rect[3] <= 330.0)
        );
    }

    #[test]
    fn stops_at_next_key_on_same_row() {
        let mut img = RgbImage::from_pixel(800, 400, Rgb([255, 255, 255]));
        scribble(&mut img, 500, 98, 4, 24); // 다른 키("주소") 줄 오른쪽 — 성명 값 자리가 아님
        let mut ks = keys();
        ks.push(KeyLabel {
            key: "주소".into(),
            label: Label::Address,
        });
        let p = page(vec![
            line("성명 :", 100.0, 100.0, 60.0),
            line("주소 :", 400.0, 100.0, 60.0),
        ]);
        let rs = ink_regions(&img, &p, &ks, &opts());
        assert_eq!(rs.len(), 1, "{rs:?}");
        assert_eq!(rs[0].label, Label::Address);
    }
}
