//! 칸 이름과 값이 한 OCR 줄로 붙어 읽힌 자리 (팩 `[mask] joints`, 0.3.0).
//!
//! "성명이미정", "생년월일1998년9월 27일", "주소서울영등포구…"처럼 인쇄된 칸 이름 바로 뒤에 값을 쓰면 OCR이 둘을 한 줄로
//! 읽는다. 탐지 사각형은 값 첫 글자 박스에서 왼쪽으로 줄 높이의 0.3배 여백을 붙여서, 왼쪽 끝이 칸 이름 끝 글자의
//! 한가운데에 놓인다. [`crate::tidy`]의 끝 맞추기는 그 글자가 누구 것인지 모르고 잉크 모양만 보기 때문에, 글자의 절반 넘게
//! 사각형 안에 있으면 값의 글자로 보고 글자 끝까지 넓혔다 ("성■", "생년월■", "주■").
//!
//! 여기서는 "값이 이 글자 박스에서 시작하고 바로 앞 글자는 탐지되지 않았다"는 사실을 쓴다:
//! 1. 값 첫 글자 박스의 왼쪽 끝 둘레에서 잉크가 없는 세로 틈을 찾아 그 틈에 사각형 왼쪽 끝을 둔다
//! 2. 그 자리를 넘어 왼쪽으로 나온 사각형은 거기서 자르고, 앞 글자 위에만 놓인 짐작 사각형은 버린다

use crate::tidy::{EDGE_PAD_G, GLYPH_GAP_G};
use crate::tight::Marks;

/// 값이 탐지되지 않은 글자 바로 뒤에서 시작하는 자리
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Joint {
    /// 값 첫 글자 박스의 왼쪽 끝
    pub x: f32,
    /// 바로 앞 글자 박스의 왼쪽 끝
    pub prev_x: f32,
    /// 값 첫 글자 박스의 위·아래
    pub y0: f32,
    pub y1: f32,
    /// 값 앞의 글이 팩에 적힌 칸 이름("성명", "휴대전화번호")으로 끝나면, 같은 OCR 줄에서 그 칸 이름이 시작하는 x.
    /// 이 범위(`key_x`~`x`)는 칸 이름이 분명해서 더 멀리 자르고, 그 위에만 놓인 짐작 사각형은 버린다
    pub key_x: Option<f32>,
}

/// 틈을 찾는 범위: 글자 박스 끝에서 왼쪽으로 (G 배수)
const BACK_G: f32 = 0.6;
/// 틈을 찾는 범위: 글자 박스 끝에서 오른쪽으로 (G 배수). 더 넓히면 값 첫 글자 안의 틈("이"의 ㅇ과 ㅣ 사이)을 고른다
const AHEAD_G: f32 = 0.5;
/// 틈의 폭을 재려고 범위 밖으로 따라가는 한도 (G 배수)
const FOLLOW_G: f32 = 2.0;
/// 사각형 왼쪽 끝이 이보다 멀리 왼쪽에 있으면 자르지 않는다 (G 배수) — 다른 값까지 덮는 사각형이다
pub(crate) const REACH_G: f32 = 2.5;
/// 서명란을 자를 때의 한도 (G 배수): 서명란은 칸 이름("성명") 전체를 덮고 있다
pub(crate) const SIGN_REACH_G: f32 = 5.0;
/// 자르고 남는 폭이 이보다 좁으면 자르지 않는다 (G 배수)
const KEEP_G: f32 = 0.5;
/// 앞 글자 위에만 놓인 사각형으로 볼 때 좌우로 봐주는 폭 (G 배수)
const SLACK_G: f32 = 0.3;
/// 칸 이름이 시작하는 x에서 왼쪽으로 봐주는 폭 (G 배수) — 줄 메움·칸 사각형은 줄 박스보다 조금 넓다
const KEY_SLACK_G: f32 = 0.6;

impl Marks {
    /// 값이 시작하는 x: `j.x` 둘레의 틈 가운데 가장 넓고 가까운 틈에서, 값의 첫 잉크 앞 여백만큼 왼쪽.
    /// 틈이 없으면(칸 이름과 값이 닿아 있거나 글자 박스가 어긋남) None — OCR 글자 박스 끝만 믿고 자르면
    /// 값의 앞부분이 드러난다 ("성명:정명)"의 글자 폭이 39·31·56·78px로 읽힌 줄)
    pub(crate) fn joint_edge(&self, j: &Joint, g: f32) -> Option<f32> {
        let h = j.y1 - j.y0;
        // 가운데 70% 높이만 본다 (위아래 끝은 표의 가로선·이웃 줄 획이 걸린다)
        let y0 = (j.y0 + 0.15 * h).max(0.0) as usize;
        let y1 = (j.y1 - 0.15 * h).ceil().max(0.0) as usize;
        let ink = |x: i64| self.col_ink(x, y0, y1);
        let x = j.x.round() as i64;
        let (lo, hi) = (x - (BACK_G * g).round() as i64, x + (AHEAD_G * g).round() as i64);
        let follow = (FOLLOW_G * g) as i64;
        let min_gap = (GLYPH_GAP_G * g).round().max(2.0) as i64;
        // (점수, 틈의 첫 칸, 틈의 마지막 칸)
        let mut best: Option<(i64, i64, i64)> = None;
        let mut c = lo;
        while c <= hi {
            if ink(c) {
                c += 1;
                continue;
            }
            let (mut a, mut b) = (c, c);
            while a > lo - follow && !ink(a - 1) {
                a -= 1;
            }
            while b < hi + follow && !ink(b + 1) {
                b += 1;
            }
            c = b + 1;
            // 오른쪽으로 끝까지 비어 있으면 값의 잉크가 가까이에 없다
            if b >= hi + follow || b - a + 1 < min_gap {
                continue;
            }
            let dist = if x < a { a - x } else { (x - b - 1).max(0) };
            let score = (b - a + 1) - dist;
            if best.is_none_or(|(s, _, _)| score > s) {
                best = Some((score, a, b));
            }
        }
        let (_, a, b) = best?;
        // 여백은 틈의 가운데를 넘지 않는다
        let first = (b + 1) as f32;
        let mid = (a + b + 1) as f32 / 2.0;
        Some((first - (EDGE_PAD_G * g).max(2.0)).max(mid))
    }

    /// 사각형 `r`의 왼쪽 끝을 같은 행의 자리(`edges` = (값이 시작하는 x, 자리))에서 자른다. 잘랐으면 그 자리
    /// `reach` = 왼쪽 끝이 이보다 멀리 왼쪽에 있으면 자르지 않는다 (픽셀)
    pub(crate) fn clip_left(r: &mut [f32; 4], edges: &[(f32, Joint)], g: f32, reach: f32) -> Option<Joint> {
        let mut done = None;
        for (x, j) in edges {
            let cy = (j.y0 + j.y1) / 2.0;
            if cy < r[1] || cy > r[3] {
                continue;
            }
            // 칸 이름이 분명한 자리는 칸 이름이 시작하는 곳까지
            let reach = j.key_x.map_or(reach, |k| reach.max(*x - k + KEY_SLACK_G * g));
            if r[0] < *x && *x - r[0] <= reach && r[2] - *x >= KEEP_G * g {
                r[0] = *x;
                done = Some(*j);
            }
        }
        done
    }

    /// 사각형 `r`이 어느 자리의 앞 글자(칸 이름이 분명한 자리는 칸 이름) 위에만 놓여 있는가
    pub(crate) fn on_prev_char(r: &[f32; 4], edges: &[(f32, Joint)], g: f32) -> bool {
        edges.iter().any(|(x, j)| {
            let cy = (j.y0 + j.y1) / 2.0;
            let left = j
                .key_x
                .map_or(j.prev_x - SLACK_G * g, |k| k.min(j.prev_x) - KEY_SLACK_G * g);
            cy >= r[1] && cy <= r[3] && r[0] >= left && r[2] <= *x + SLACK_G * g
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tidy::TidyKind;
    use image::{Rgb, RgbImage};
    use ocr::{OcrLine, OcrPage};
    use rulepack::InkDef;

    fn ink_opts() -> InkDef {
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

    fn line(text: &str, r: [f32; 4]) -> OcrLine {
        let n = text.chars().count().max(1) as f32;
        let w = (r[2] - r[0]) / n;
        OcrLine {
            text: text.to_string(),
            confidence: 0.99,
            poly: [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]],
            char_boxes: (0..text.chars().count())
                .map(|i| [r[0] + w * i as f32, r[1], r[0] + w * (i + 1) as f32, r[3]])
                .collect(),
        }
    }

    fn block(img: &mut RgbImage, x0: u32, x1: u32, y: u32) {
        for yy in y..y + 20 {
            for xx in x0..x1 {
                img.put_pixel(xx, yy, Rgb([0, 0, 0]));
            }
        }
    }

    /// 키 두 글자(x 40~56, 60~76), 틈 `gap`, 값 세 글자(폭 16, 틈 4)
    fn page(gap: u32) -> (RgbImage, OcrPage) {
        let mut img = RgbImage::from_pixel(600, 200, Rgb([255, 255, 255]));
        block(&mut img, 40, 56, 50);
        block(&mut img, 60, 76, 50);
        let v = 76 + gap;
        for k in 0..3 {
            block(&mut img, v + k * 20, v + k * 20 + 16, 50);
        }
        // 다른 인쇄 줄 (글자 높이 G를 재는 데 쓰인다)
        for k in 0..6 {
            block(&mut img, 40 + k * 20, 56 + k * 20, 120);
        }
        let page = OcrPage {
            width: 600,
            height: 200,
            replaced: Vec::new(),
            lines: vec![
                line("성명홍길동", [40.0, 46.0, (v + 56) as f32, 74.0]),
                line("머리글머리글", [40.0, 116.0, 156.0, 144.0]),
            ],
        };
        (img, page)
    }

    #[test]
    fn edge_goes_to_the_gap_between_key_and_value() {
        let (img, page) = page(10);
        let marks = Marks::new(&img, &page, &ink_opts(), 40).unwrap();
        // OCR이 준 글자 박스 끝(x 80)은 틈(76~86) 안에 있다
        let j = Joint { x: 80.0, prev_x: 60.0, y0: 46.0, y1: 74.0, key_x: None };
        let x = marks.joint_edge(&j, 20.0).unwrap();
        assert!((81.0..=86.0).contains(&x), "{x}");
    }

    #[test]
    fn no_edge_when_key_and_value_touch() {
        let (img, page) = page(0);
        let marks = Marks::new(&img, &page, &ink_opts(), 40).unwrap();
        let j = Joint { x: 76.0, prev_x: 60.0, y0: 46.0, y1: 74.0, key_x: None };
        // 둘레의 틈은 글자 안의 틈(4px)뿐이다 → 키 "명" 앞의 틈(56~60)도 고르지 않는다
        assert_eq!(marks.joint_edge(&j, 40.0), None);
    }

    #[test]
    fn tidy_keeps_the_key_letter_visible_at_a_joint() {
        let (img, page) = page(10);
        let marks = Marks::new(&img, &page, &ink_opts(), 40).unwrap();
        // 탐지 사각형의 왼쪽 끝 x=64는 키 "명"(60~76)의 대부분을 안에 둔다. 잉크 사각형은 "명" 위에만 있다
        let rects = [[64.0, 46.0, 148.0, 74.0], [58.0, 46.0, 80.0, 74.0]];
        let kinds = [TidyKind::Det, TidyKind::Ink];
        let j = Joint { x: 80.0, prev_x: 60.0, y0: 46.0, y1: 74.0, key_x: None };
        let plain = marks.tidy(&rects, &kinds);
        assert!(plain.iter().any(|(_, r)| r[0] < 76.0), "{plain:?}");
        let out = marks.tidy_at(&rects, &kinds, &[j]);
        assert_eq!(out.len(), 1, "{out:?}");
        let r = out[0].1;
        assert!(r[0] > 76.0 && r[0] <= 86.0, "{r:?}");
        assert!(r[2] >= 142.0, "{r:?}");
    }

    #[test]
    fn far_or_other_row_rects_are_not_clipped() {
        let j = Joint { x: 80.0, prev_x: 60.0, y0: 46.0, y1: 74.0, key_x: None };
        let edges = [(82.0, j)];
        // 왼쪽 끝이 G × 2.5보다 멀다
        let mut far = [10.0, 46.0, 148.0, 74.0];
        assert!(Marks::clip_left(&mut far, &edges, 20.0, REACH_G * 20.0).is_none());
        // 다른 행
        let mut other = [66.0, 100.0, 148.0, 128.0];
        assert!(Marks::clip_left(&mut other, &edges, 20.0, REACH_G * 20.0).is_none());
        assert!(!Marks::on_prev_char(&other, &edges, 20.0));
    }

    #[test]
    fn a_known_key_is_cut_and_cleared_from_its_start() {
        // 칸 이름이 x 20에서 시작한다: 왼쪽 끝이 멀어도 자르고, 칸 이름 전체 위의 짐작 사각형도 버린다
        let j = Joint { x: 80.0, prev_x: 60.0, y0: 46.0, y1: 74.0, key_x: Some(20.0) };
        let edges = [(82.0, j)];
        let mut far = [10.0, 46.0, 148.0, 74.0];
        assert!(Marks::clip_left(&mut far, &edges, 20.0, REACH_G * 20.0).is_some());
        assert_eq!(far[0], 82.0);
        assert!(Marks::on_prev_char(&[18.0, 46.0, 80.0, 74.0], &edges, 20.0));
        // 칸 이름보다 왼쪽에서 시작하는 사각형은 다른 글도 덮고 있다
        assert!(!Marks::on_prev_char(&[0.0, 46.0, 80.0, 74.0], &edges, 20.0));
    }
}
