//! OCR이 못 읽은 서명 찾기 (팩 `[signature] unread_ink`, 0.3.0).
//!
//! "신청인        박동우(서명 또는 인)"처럼 손으로 쓴 이름이 인쇄된 "(서명 또는 인)"에 바짝 붙어 있으면, OCR이 그 덩어리를
//! 글자 영역으로 잡지 못해 줄이 통째로 빠진다. 앵커 글자가 없으니 서명란도 찾지 못했다 (law_api_s5 서명 6개).
//!
//! 글자를 읽지 않고 잉크만으로 찾는다:
//! 1. 모든 OCR 줄 안의 잉크와 표 선을 지운다 → 남는 것은 OCR이 읽지 못한 잉크
//! 2. 남은 잉크를 덩어리로 묶는다 ([`crate::ink`]와 같은 방법)
//! 3. 글자 크기이고 글자 넷 이상의 폭인 묶음 가운데 (이름과 "(서명 또는 인)"이 한 덩어리로 남는다)
//!    - 쪽의 가장 아래 날짜 줄("2026년 4월 21일")보다 아래에 있고 (서명은 날짜 줄 다음에 온다)
//!    - 같은 행 왼쪽에 OCR 줄이 있는 것("신청인", "보호자" — 낱말은 보지 않는다)
//!
//! 폭을 글자 넷으로 둔 까닭: 표 머리글 칸의 못 읽은 인쇄 글자("품명")와 결재 칸의 테두리 조각이 글자 두셋 폭으로 잡혔다.
//! 칸막이 선으로 거르면 표 안의 서명("전입자(신고인) | 배영진(서명 또는 인)")을 놓친다
//!    을 서명으로 본다

use image::RgbImage;
use ocr::OcrPage;
use rulepack::InkDef;

use crate::ink::{blobs, clear_quad, clear_rules, join, std_line_h};
use crate::line_rect;

/// 묶음의 최소 폭 (H 배수) — 글자 넷
const MIN_W_H: f32 = 4.0;
/// 묶음의 최대 폭 (H 배수) — 이보다 길면 그림·무늬
const MAX_W_H: f32 = 20.0;
/// 날짜 줄에서 아래로 이 거리 안만 본다 (H 배수) — 쪽 아래의 안내 그림·바코드는 서명이 아니다
const BELOW_DATE_H: f32 = 8.0;
/// 같은 행으로 보는 세로 겹침 (왼쪽 줄 높이 대비)
const ROW_OVERLAP: f32 = 0.3;
/// 묶음 넓이에서 잉크가 차지하는 비율 한도 — 이보다 빽빽하면 그림·도장
const MAX_FILL: f32 = 0.6;

/// 쪽의 가장 아래 날짜 줄(숫자 + 년·월·일이 한 행에 있음)의 y 중심. "2026년" / "4월" / "21일"처럼 나뉘어 읽힌 줄도 센다
fn last_date_y(page: &OcrPage, hh: f32) -> Option<f32> {
    let rows: Vec<(f32, &str)> = page
        .lines
        .iter()
        .filter(|l| l.text.chars().count() <= 20 && l.text.chars().any(|c| c.is_ascii_digit()))
        .map(|l| {
            let r = line_rect(&l.poly);
            ((r[1] + r[3]) / 2.0, l.text.as_str())
        })
        .collect();
    rows.iter()
        .filter(|(y, _)| {
            let has = |c: char| rows.iter().any(|(y2, t)| (y - y2).abs() <= 0.6 * hh && t.contains(c));
            has('년') && has('월') && has('일')
        })
        .map(|(y, _)| *y)
        .fold(None, |a: Option<f32>, y| Some(a.map_or(y, |a| a.max(y))))
}

/// OCR이 못 읽은 서명의 범위들 (여백 없음)
pub fn unread_signs(img: &RgbImage, page: &OcrPage, o: &InkDef) -> Vec<[f32; 4]> {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let Some(hh) = std_line_h(page, o.printed_min_conf) else {
        return Vec::new();
    };
    let Some(date_y) = last_date_y(page, hh) else {
        return Vec::new();
    };
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut dark = vec![false; w * h];
    for (x, y, p) in img.enumerate_pixels() {
        let lum =
            (299 * u32::from(p.0[0]) + 587 * u32::from(p.0[1]) + 114 * u32::from(p.0[2])) / 1000;
        dark[y as usize * w + x as usize] = lum < u32::from(o.dark_max);
    }
    for l in &page.lines {
        clear_quad(&mut dark, w, h, &l.poly);
    }
    clear_rules(&mut dark, w, h, (o.rule_len_h * hh).ceil().max(2.0) as usize);
    let ink = dark.clone();
    let lines: Vec<[f32; 4]> = page.lines.iter().map(|l| line_rect(&l.poly)).collect();
    join(&blobs(img, &mut dark, w, h, hh), o.join_gap_h * hh)
        .into_iter()
        .filter(|g| {
            let (gw, gh) = (g[2] - g[0], g[3] - g[1]);
            let cy = (g[1] + g[3]) / 2.0;
            if gh < o.min_size_h.max(0.6) * hh
                || gh > o.max_size_h * hh
                || gw < MIN_W_H * hh
                || gw > MAX_W_H * hh
                || cy <= date_y + 0.5 * hh
                || cy > date_y + BELOW_DATE_H * hh
            {
                return false;
            }
            // 같은 행 왼쪽의 OCR 줄 (서명하는 사람을 가리키는 낱말)
            // 같은 행: 손글씨는 인쇄 줄보다 조금 아래로 내려와 있어서, 줄 높이의 30% 이상 겹치면 같은 행으로 본다
            let beside = lines.iter().any(|l| {
                g[3].min(l[3]) - g[1].max(l[1]) >= ROW_OVERLAP * (l[3] - l[1])
                    && l[2] <= g[0] + hh
            });
            if !beside {
                return false;
            }
            let (x0, y0, x1, y1) = (g[0] as usize, g[1] as usize, (g[2] as usize).min(w), (g[3] as usize).min(h));
            let n = (y0..y1).map(|y| ink[y * w + x0..y * w + x1].iter().filter(|b| **b).count()).sum::<usize>();
            (n as f32) <= MAX_FILL * gw * gh
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;
    use ocr::OcrLine;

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

    /// 획 모양 잉크: 세로 막대를 6px마다 (묶음 넓이의 절반쯤만 잉크)
    fn scribble(img: &mut RgbImage, x0: u32, x1: u32, y0: u32, y1: u32) {
        for x in (x0..x1).step_by(6) {
            for y in y0..y1 {
                for xx in x..x + 3 {
                    img.put_pixel(xx, y, Rgb([10, 10, 60]));
                }
            }
        }
    }

    #[test]
    fn unread_ink_right_of_a_label_below_the_date_is_a_signature() {
        let mut img = RgbImage::from_pixel(800, 400, Rgb([255, 255, 255]));
        // 날짜 줄 아래 "신청인" 오른쪽의 못 읽은 잉크, 날짜 줄 위의 못 읽은 잉크, 왼쪽에 줄이 없는 잉크
        scribble(&mut img, 400, 580, 150, 180);
        scribble(&mut img, 400, 580, 20, 50);
        scribble(&mut img, 100, 280, 300, 330);
        // 글자 둘 폭의 못 읽은 잉크 (표 머리글)
        scribble(&mut img, 620, 680, 150, 180);
        let page = OcrPage {
            width: 800,
            height: 400,
            replaced: Vec::new(),
            lines: vec![
                line("2026년 4월 21일", [400.0, 90.0, 640.0, 120.0]),
                line("신청인", [100.0, 150.0, 190.0, 180.0]),
                line("제목글제목글", [100.0, 60.0, 280.0, 90.0]),
            ],
        };
        let out = unread_signs(&img, &page, &ink_opts());
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(out[0][0] >= 398.0 && out[0][2] <= 582.0 && out[0][1] >= 148.0 && out[0][3] <= 182.0, "{out:?}");
        // 날짜 줄이 없으면 찾지 않는다
        let mut no_date = page;
        no_date.lines.remove(0);
        assert!(unread_signs(&img, &no_date, &ink_opts()).is_empty());
    }
}
