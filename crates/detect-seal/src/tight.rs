//! 짐작으로 잡은 칸 줄이기 (팩 `[mask] tight`): 서명란·빈 값·서명 줄 이름은 글자를 못 읽었을 때를 대비해 줄 높이의
//! 몇 배짜리 고정 크기로 잡는다. 그 칸을 안에 실제로 적힌 범위로 줄인다
//!
//! - 적힌 것 = 주변 종이 밝기(가로세로 2H 구역의 휘도 80 백분위)보다 `contrast` 넘게 어두운 픽셀에서
//!   표 선(가로·세로로 `[ink] rule_len_h` × H 이상 이어진 잉크)을 뺀 것
//! - 빈 값 칸 ([`Marks::value`]): 칸 안의 적힌 것 전부. 없으면 None — 빈 칸은 가리지 않는다
//! - 서명 칸 ([`Marks::sign`]): 다른 행의 인쇄 OCR 줄(신뢰도 ≥ `printed_min_conf`, 높이 ≤ `printed_max_h` × H) 안 잉크는
//!   세지 않는다 — 서명란이 위아래 줄의 인쇄 글자에 걸쳐 있어도 그 글자 때문에 넓어지지 않게. 서명 줄과 같은 행의 줄은
//!   인쇄 줄이어도 센다 (이름·서명이 앵커 글자 위나 옆 줄에 겹쳐 있음). 같은 행 = 쪽 기울기를 뺀 줄 중심 높이 차가
//!   줄 높이 절반 미만 (`mask::page_text`가 행을 묶는 기준과 같음 — 기울어진 쪽에서 옆 칸 줄이 위아래로 어긋나도 같은 행)
//! - 결과 = 적힌 범위 + 여백. 원래 칸 밖으로는 넓히지 않는다 (줄이기만 함)
//!
//! 밝기 기준을 쪽 전체에 하나(예: 휘도 < 180)로 두면 안 된다. 그림자가 진 사진은 종이 전체가 그 기준보다 어두워
//! 긴 연속으로 잡히고, 표 선을 지울 때 그 안의 잉크까지 지워져 칸이 엉뚱하게 줄어든다 (dev2_s45 s45_0031 이름 유출)

use image::RgbImage;
use ocr::OcrPage;
use rulepack::InkDef;

use crate::ink::{clear_rules, left_h, std_line_h};
use crate::line_rect;

/// 덧말 줄로 보는 최소 OCR 신뢰도. 인쇄 줄 기준(0.9)보다 낮다 — "(또는 층권번호)"처럼 한 글자를 틀리게 읽은
/// 인쇄 덧말(신뢰도 0.89)이 손글씨로 잡혔다
pub(crate) const NOTE_MIN_CONF: f32 = 0.75;
/// 이보다 픽셀이 적으면 적힌 것이 없다고 본다 (잡티)
pub(crate) const MIN_PIXELS: usize = 12;

/// 쪽의 "적힌 것" 지도 (쪽마다 한 번 만든다)
pub struct Marks {
    pub(crate) w: usize,
    pub(crate) h: usize,
    /// 어두운 픽셀 − 표 선
    pub(crate) all: Vec<bool>,
    /// OCR 줄마다 (4점, 박스, 인쇄 줄인가)
    pub(crate) lines: Vec<([[f32; 2]; 4], [f32; 4], bool)>,
    /// OCR 줄마다 숫자가 둘 이상 들어 있는가 (`lines`와 같은 순서). 숫자가 든 줄은 머리글이 아니라 적힌 값이다
    pub(crate) has_digits: Vec<bool>,
    /// OCR 줄마다 괄호 덧말·안내문인가 (`lines`와 같은 순서): "(" 또는 "※"·"*"로 시작하고 숫자가 둘 미만이며
    /// 신뢰도가 [`NOTE_MIN_CONF`] 이상. 이런 줄의 잉크는 손으로 쓴 값이 아니다
    pub(crate) notes: Vec<bool>,
    /// 쪽 기울기 (긴 줄 윗변 기울기의 중앙값)
    pub(crate) slope: f32,
    /// 쪽 표준 줄 높이 H
    pub(crate) std_h: f32,
}

/// 구역(`block` × `block` 픽셀)마다 종이 밝기 = 구역 안 휘도의 80 백분위 → (구역별 값, 가로 구역 수).
/// 쪽 전체에 밝기 기준 하나를 쓰면 그림자가 진 사진에서 종이까지 어둡게 잡힌다. 80 백분위는 구역의 20% 이상이 종이면 종이 밝기
fn paper_levels(lum: &[u8], w: usize, h: usize, block: usize) -> (Vec<u8>, usize) {
    let (bw, bh) = (w.div_ceil(block), h.div_ceil(block));
    let mut hist = vec![[0u32; 256]; bw * bh];
    for y in 0..h {
        let row = (y / block) * bw;
        for x in 0..w {
            hist[row + x / block][usize::from(lum[y * w + x])] += 1;
        }
    }
    let levels = hist
        .iter()
        .map(|hg| {
            let total: u32 = hg.iter().sum();
            let mut acc = 0;
            // 어두운 쪽부터 세어 80%를 넘는 첫 휘도
            (0..=255u8)
                .find(|&v| {
                    acc += hg[usize::from(v)];
                    acc * 5 > total * 4
                })
                .unwrap_or(255)
        })
        .collect();
    (levels, bw)
}

/// 점이 볼록 4점 다각형 안에 있는가 (네 변 모두에서 같은 쪽)
pub(crate) fn in_quad(q: &[[f32; 2]; 4], x: f32, y: f32) -> bool {
    let mut sign = 0.0f32;
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        let c = (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]);
        if c != 0.0 {
            if sign != 0.0 && c.signum() != sign {
                return false;
            }
            sign = c.signum();
        }
    }
    true
}

impl Marks {
    /// `contrast`: 주변 종이 밝기보다 이 값(휘도) 넘게 어두운 픽셀을 적힌 것으로
    pub fn new(img: &RgbImage, page: &OcrPage, o: &InkDef, contrast: u8) -> Option<Self> {
        let (w, h) = (img.width() as usize, img.height() as usize);
        if w == 0 || h == 0 {
            return None;
        }
        let std_h = std_line_h(page, o.printed_min_conf)?;
        let lum: Vec<u8> = img
            .pixels()
            .map(|p| {
                ((299 * u32::from(p.0[0]) + 587 * u32::from(p.0[1]) + 114 * u32::from(p.0[2]))
                    / 1000) as u8
            })
            .collect();
        // 종이 밝기는 가로세로 2H 구역마다 따로 (글자·서명이 구역의 80%를 넘게 채우지 않는 크기)
        let block = ((2.0 * std_h) as usize).max(16);
        let (paper, bw) = paper_levels(&lum, w, h, block);
        let mut all = vec![false; w * h];
        for y in 0..h {
            for x in 0..w {
                let level = paper[(y / block) * bw + x / block];
                all[y * w + x] = u16::from(lum[y * w + x]) + u16::from(contrast) < u16::from(level);
            }
        }
        clear_rules(
            &mut all,
            w,
            h,
            (o.rule_len_h * std_h).ceil().max(2.0) as usize,
        );
        let mut slopes: Vec<f32> = page
            .lines
            .iter()
            .filter_map(|l| {
                let dx = l.poly[1][0] - l.poly[0][0];
                (dx > 80.0).then(|| (l.poly[1][1] - l.poly[0][1]) / dx)
            })
            .collect();
        slopes.sort_by(f32::total_cmp);
        Some(Marks {
            w,
            h,
            all,
            lines: page
                .lines
                .iter()
                .map(|l| {
                    let printed =
                        l.confidence >= o.printed_min_conf && left_h(l) <= o.printed_max_h * std_h;
                    (l.poly, line_rect(&l.poly), printed)
                })
                .collect(),
            has_digits: page
                .lines
                .iter()
                .map(|l| l.text.chars().filter(char::is_ascii_digit).count() >= 2)
                .collect(),
            notes: page
                .lines
                .iter()
                .map(|l| {
                    let t = l.text.trim_start();
                    l.confidence >= NOTE_MIN_CONF
                        && t.starts_with(['(', '（', '※', '*'])
                        && t.chars().filter(char::is_ascii_digit).count() < 2
                        // 서명 자리 글자("(서명 또는 인)")는 뺀다: 서명을 그 위에 겹쳐 쓴다
                        && !t.contains("서명")
                        && !t.contains("인)")
                })
                .collect(),
            slope: slopes.get(slopes.len() / 2).copied().unwrap_or(0.0),
            std_h,
        })
    }

    /// 두 줄 박스가 같은 행인가 (쪽 기울기를 뺀 중심 높이 차 < 낮은 쪽 줄 높이의 절반)
    pub(crate) fn same_row(&self, a: &[f32; 4], b: &[f32; 4]) -> bool {
        let yc = |r: &[f32; 4]| (r[1] + r[3]) / 2.0 - self.slope * (r[0] + r[2]) / 2.0;
        (yc(a) - yc(b)).abs() < 0.5 * (a[3] - a[1]).min(b[3] - b[1]).max(4.0)
    }

    /// `r` 안에서 적힌 것의 경계. `own` = 서명 줄 박스: 이 줄과 다른 행인 인쇄 줄 안의 잉크는 세지 않는다. None이면 모두 센다
    pub(crate) fn bounds(&self, r: [f32; 4], own: Option<[f32; 4]>) -> Option<[f32; 4]> {
        let x0 = r[0].max(0.0) as usize;
        let y0 = r[1].max(0.0) as usize;
        let x1 = (r[2].ceil().max(0.0) as usize).min(self.w);
        let y1 = (r[3].ceil().max(0.0) as usize).min(self.h);
        // 세지 않을 줄: 칸에 걸친 인쇄 줄 가운데 서명 줄과 다른 행
        let skip: Vec<&[[f32; 2]; 4]> = own.map_or(Vec::new(), |own| {
            self.lines
                .iter()
                .filter(|(_, b, printed)| {
                    *printed
                        && b[0] < r[2]
                        && r[0] < b[2]
                        && b[1] < r[3]
                        && r[1] < b[3]
                        && !self.same_row(&own, b)
                })
                .map(|(q, _, _)| q)
                .collect()
        });
        let mut n = 0;
        let mut b = [usize::MAX, usize::MAX, 0, 0];
        for y in y0..y1 {
            for x in x0..x1 {
                if self.all[y * self.w + x]
                    && !skip
                        .iter()
                        .any(|q| in_quad(q, x as f32 + 0.5, y as f32 + 0.5))
                {
                    n += 1;
                    b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
                }
            }
        }
        (n >= MIN_PIXELS).then(|| {
            [
                b[0] as f32,
                b[1] as f32,
                (b[2] + 1) as f32,
                (b[3] + 1) as f32,
            ]
        })
    }

    /// 경계에 여백(`pad_h` × H)을 주되 원래 칸 `r` 밖으로는 나가지 않게
    fn padded(&self, b: [f32; 4], r: [f32; 4], pad_h: f32) -> [f32; 4] {
        let p = pad_h * self.std_h;
        [
            (b[0] - p).max(r[0]),
            (b[1] - p).max(r[1]),
            (b[2] + p).min(r[2]),
            (b[3] + p).min(r[3]),
        ]
    }

    /// 빈 값 칸: 칸 안에 적힌 범위 (+ 여백). 적힌 것이 없으면 None
    pub fn value(&self, r: [f32; 4], pad_h: f32) -> Option<[f32; 4]> {
        self.bounds(r, None).map(|b| self.padded(b, r, pad_h))
    }

    /// 서명 칸: 서명 줄 박스 `own`과 같은 행의 잉크 + 다른 행 인쇄 줄 밖의 잉크 범위 (+ 여백).
    /// 적힌 것을 못 찾으면 원래 칸 그대로 (서명 칸은 버리지 않는다)
    pub fn sign(&self, r: [f32; 4], own: [f32; 4], pad_h: f32) -> [f32; 4] {
        self.bounds(r, Some(own))
            .map_or(r, |b| self.padded(b, r, pad_h))
    }

    /// 서명 칸인데 서명 줄을 모를 때: `r`에 가로로 걸치고 가운데 높이를 지나는 OCR 줄 가운데 중심 높이가 가장 가까운 줄을
    /// 서명 줄로 본다. 높이가 3H 넘는 줄(대각선 워터마크 등)은 후보에서 뺀다 — 쪽 절반을 덮는 워터마크 줄이 서명 줄로 뽑히면
    /// 진짜 서명 줄이 "다른 행의 인쇄 줄"이 되어 잉크를 하나도 못 센다. 그런 줄이 없으면 인쇄 줄 안 잉크도 모두 센다
    pub fn sign_auto(&self, r: [f32; 4], pad_h: f32) -> [f32; 4] {
        let cy = (r[1] + r[3]) / 2.0;
        let own = self
            .lines
            .iter()
            .map(|(_, b, _)| b)
            .filter(|l| {
                l[1] <= cy
                    && cy <= l[3]
                    && l[0] < r[2]
                    && r[0] < l[2]
                    && l[3] - l[1] <= 3.0 * self.std_h
            })
            .min_by(|a, b| {
                let d = |l: &[f32; 4]| ((l[1] + l[3]) / 2.0 - cy).abs();
                d(a).total_cmp(&d(b))
            })
            .copied();
        self.bounds(r, own).map_or(r, |b| self.padded(b, r, pad_h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;
    use ocr::OcrLine;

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

    /// 인쇄 줄 하나 (신뢰도 0.99, 글자 박스 없음)
    fn line(text: &str, r: [f32; 4]) -> OcrLine {
        OcrLine {
            text: text.into(),
            confidence: 0.99,
            poly: [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]],
            char_boxes: vec![],
        }
    }

    /// 글자·손글씨처럼 짧게 끊긴 잉크: 세로 줄무늬 (한 열 걸러 칠함 — 가로로 이어진 길이가 1px라 표 선으로 보지 않음).
    /// 폭을 홀수로 주면 양 끝 열이 모두 칠해진다
    fn ink(img: &mut RgbImage, r: [u32; 4], c: [u8; 3]) {
        for y in r[1]..r[3] {
            for x in (r[0]..r[2]).step_by(2) {
                img.put_pixel(x, y, Rgb(c));
            }
        }
    }

    /// 표 선처럼 이어진 잉크
    fn solid(img: &mut RgbImage, r: [u32; 4], c: [u8; 3]) {
        for y in r[1]..r[3] {
            for x in r[0]..r[2] {
                img.put_pixel(x, y, Rgb(c));
            }
        }
    }

    /// 줄 높이 20: 윗줄(주소, y 60~80) / 서명 줄(성명 (인), y 100~120) / 아랫줄(연락처:, y 140~160)
    fn page() -> OcrPage {
        OcrPage {
            width: 600,
            height: 300,
            replaced: Vec::new(),
            lines: vec![
                line("주소: 어디", [100.0, 60.0, 400.0, 80.0]),
                line("성명 (인)", [100.0, 100.0, 220.0, 120.0]),
                line("연락처:", [100.0, 140.0, 170.0, 160.0]),
            ],
        }
    }

    #[test]
    fn empty_value_cell_is_dropped_and_written_cell_shrinks_to_ink() {
        let mut img = RgbImage::from_pixel(600, 300, Rgb([250, 250, 245]));
        // 인쇄 글자 (세 줄)
        ink(&mut img, [100, 64, 401, 76], [30, 30, 30]);
        ink(&mut img, [100, 104, 141, 116], [30, 30, 30]);
        ink(&mut img, [100, 144, 169, 156], [30, 30, 30]);
        let m = Marks::new(&img, &page(), &opts(), 40).unwrap();
        // "연락처:" 오른쪽 칸: 아무것도 없음 → 가리지 않음
        let cell = [170.0, 140.0, 280.0, 160.0];
        assert_eq!(m.value(cell, 0.2), None);
        // 연한 펜(휘도 약 160, 종이 249보다 89 어두움)으로 적은 값: 적힌 범위 + 여백 4px, 칸 밖으로는 안 나감
        ink(&mut img, [200, 145, 241, 158], [160, 160, 165]);
        let m = Marks::new(&img, &page(), &opts(), 40).unwrap();
        assert_eq!(m.value(cell, 0.2), Some([196.0, 141.0, 245.0, 160.0]));
        // 기준을 100으로 올리면 연한 펜을 못 봄
        let strict = Marks::new(&img, &page(), &opts(), 100).unwrap();
        assert_eq!(strict.value(cell, 0.2), None);
    }

    #[test]
    fn shadowed_paper_is_not_ink() {
        // 왼쪽(x < 320)에 그림자가 진 사진: 종이 휘도 150. 쪽 전체에 고정 기준(휘도 < 180)을 쓰면 종이까지 적힌 것으로 잡힌다
        let mut img = RgbImage::from_pixel(600, 300, Rgb([250, 250, 245]));
        solid(&mut img, [0, 0, 320, 300], [150, 150, 150]);
        ink(&mut img, [100, 104, 141, 116], [70, 70, 70]); // 그림자 속 인쇄 글자 "성명"
        ink(&mut img, [150, 100, 231, 124], [40, 50, 110]); // 그림자 속 손글씨 이름
        let m = Marks::new(&img, &page(), &opts(), 40).unwrap();
        // 서명 칸: 그림자 속 손글씨까지가 범위 (칸 왼쪽 끝 120 ~ 손글씨 끝 231)
        let own = [100.0, 100.0, 220.0, 120.0];
        assert_eq!(
            m.sign([120.0, 70.0, 400.0, 150.0], own, 0.0),
            [120.0, 100.0, 231.0, 124.0]
        );
        // 그림자 속 빈 칸은 그대로 빈 칸
        assert_eq!(m.value([170.0, 140.0, 280.0, 160.0], 0.2), None);
    }

    #[test]
    fn sign_cell_shrinks_to_own_row_and_ignores_printed_neighbors() {
        let mut img = RgbImage::from_pixel(600, 300, Rgb([250, 250, 245]));
        ink(&mut img, [100, 64, 401, 76], [30, 30, 30]);
        ink(&mut img, [100, 104, 141, 116], [30, 30, 30]);
        ink(&mut img, [100, 144, 169, 156], [30, 30, 30]);
        // 서명: 서명 줄에 겹치고(x 130~215) 줄 아래로 6px 더 내려옴 (y 102~126)
        ink(&mut img, [130, 102, 215, 126], [40, 40, 120]);
        let m = Marks::new(&img, &page(), &opts(), 40).unwrap();
        // 짐작 칸: 왼쪽 여백까지 나가고 위아래 줄에 걸침
        let guess = [40.0, 70.0, 280.0, 150.0];
        let own = [100.0, 100.0, 220.0, 120.0];
        let r = m.sign(guess, own, 0.2);
        // 왼쪽은 "성명" 글자 시작, 오른쪽은 서명 끝, 위는 서명 줄, 아래는 서명이 내려온 곳까지 (+ 여백 4px)
        assert_eq!(r, [96.0, 98.0, 219.0, 130.0]);
        // 서명 줄을 몰라도 가운데 높이에 걸친 줄을 찾아 같은 결과
        assert_eq!(m.sign_auto([40.0, 80.0, 280.0, 140.0], 0.2), r);
        // 쪽을 크게 덮는 워터마크 줄(높이 200)이 있어도 서명 줄로 뽑지 않음
        let mut p = page();
        p.lines.push(line("사본", [20.0, 20.0, 580.0, 220.0]));
        let m2 = Marks::new(&img, &p, &opts(), 40).unwrap();
        assert_eq!(m2.sign_auto([40.0, 80.0, 280.0, 140.0], 0.2), r);
        // 표 선(길이 ≥ 3H)은 적힌 것이 아님: 칸 아래 가로선이 있어도 범위가 같음
        solid(&mut img, [40, 134, 300, 136], [20, 20, 20]);
        let m = Marks::new(&img, &page(), &opts(), 40).unwrap();
        assert_eq!(m.sign(guess, own, 0.2), r);
        // 적힌 것이 전혀 없는 서명 칸은 원래 칸 그대로
        let blank = [420.0, 200.0, 560.0, 260.0];
        assert_eq!(m.sign(blank, [420.0, 220.0, 560.0, 240.0], 0.2), blank);
    }

    #[test]
    fn printed_line_in_same_row_counts_even_when_page_is_tilted() {
        // 오른쪽으로 갈수록 0.05씩 내려가는 쪽: 이름 줄(x 100~260)과 앵커 줄(x 300~400)은 같은 행인데
        // 앵커 줄이 약 10px 아래에 있다. 윗줄(주소)은 다른 행
        let tilt = |x: f32, y: f32, w: f32, h: f32| OcrLine {
            text: "가".into(),
            confidence: 0.99,
            poly: [
                [x, y],
                [x + w, y + 0.05 * w],
                [x + w, y + 0.05 * w + h],
                [x, y + h],
            ],
            char_boxes: vec![],
        };
        let p = OcrPage {
            width: 600,
            height: 300,
            replaced: Vec::new(),
            lines: vec![
                tilt(100.0, 60.0, 300.0, 20.0),
                tilt(100.0, 100.0, 160.0, 20.0),
                tilt(300.0, 110.0, 100.0, 20.0),
            ],
        };
        let mut img = RgbImage::from_pixel(600, 300, Rgb([250, 250, 245]));
        ink(&mut img, [150, 68, 251, 78], [30, 30, 30]); // 윗줄 글자
        ink(&mut img, [200, 106, 251, 122], [30, 30, 30]); // 이름 (인쇄, 같은 행)
        ink(&mut img, [310, 116, 361, 130], [30, 30, 30]); // 앵커 글자
        let m = Marks::new(&img, &p, &opts(), 40).unwrap();
        let own = line_rect(&p.lines[2].poly);
        // 짐작 칸이 윗줄과 이름 줄에 걸침: 이름은 범위에 들고(x 200부터), 윗줄 글자(y 68~78)는 들지 않음
        let r = m.sign([180.0, 62.0, 420.0, 150.0], own, 0.0);
        assert_eq!(r, [200.0, 106.0, 361.0, 130.0]);
    }
}
