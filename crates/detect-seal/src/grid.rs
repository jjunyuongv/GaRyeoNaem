//! 표의 세로 칸막이 선 지도. 짐작으로 잡는 값 자리(필드·빈 값·잉크)가 옆 칸으로 넘어가지 않게 막는다.
//!
//! 계약서는 "성명: 홍길동"처럼 값이 칸 이름 오른쪽에 있지만, 표로 된 서식은 "성명" 머리글 오른쪽에 다음 머리글이 있다.
//! 칸막이 선을 모르면 옆 머리글("기본공제")을 값으로 보고 가린다 (2026-11-26, 법령 서식 세트 `law_forms_s4`).
//!
//! 세로로 `RULE_LEN_H` × H 이상 이어진 가는 잉크를 칸막이 선으로 본다. 기울어진 스캔·사진은 선이 한 열에 이어지지 않아
//! 선을 못 찾고, 그때는 아무것도 막지 않는다 (예전과 같게 동작).

use image::RgbImage;
use pii_core::Label;
use rulepack::{SURNAMES, SURNAMES2};

/// 이보다 어두우면 선의 잉크
const LINE_LUMA: u32 = 200;
/// 옅은 회색 선: 이보다 어둡고 양옆(4픽셀 떨어진 곳)보다 `FAINT_STEP` 넘게 어두운 가는 선
const FAINT_LUMA: u32 = 238;
const FAINT_STEP: u32 = 12;
/// 칸막이 선의 최소 길이 (쪽 표준 줄 높이 배수)
const RULE_LEN_H: f32 = 2.5;
/// 네모 글자칸의 선은 짧다 (여권 신청서: 칸 높이가 줄 높이의 1.1~1.5배). 이 길이의 선은 글자칸 줄을 찾을 때만 쓴다 —
/// 값 자리를 끊는 데 쓰면 손글씨의 긴 세로획이 칸막이로 잡힌다. 글자칸 줄은 같은 간격의 선이 다섯 개 넘게 이어져야 해서
/// 세로획 몇 개로는 잡히지 않는다
const BOX_LEN_H: f32 = 0.8;
/// 글자칸 하나의 간격(칸 폭 + 틈) 범위와 칸 높이의 한도 (줄 높이 배수)
const BOX_PITCH_MIN_H: f32 = 0.8;
const BOX_PITCH_MAX_H: f32 = 3.5;
const BOX_HEIGHT_MAX_H: f32 = 3.0;
/// 선으로 보는 최대 굵기 (줄 높이 배수, 최소 6픽셀). 더 넓은 어두운 곳은 그림자·음영이다
const RULE_WIDTH_H: f32 = 0.25;
/// 값을 적을 수 있는 칸의 최소 폭 (줄 높이 배수). 더 좁은 옆 칸은 값 칸이 아니다 (세로로 쓴 머리글 칸)
const MIN_VALUE_CELL_H: f32 = 3.0;
/// 이 신뢰도 이상으로 읽힌 줄은 인쇄 글자로 본다
pub(crate) const PRINTED_CONF: f32 = 0.9;

/// 주소에 흔한 글자
const ADDRESS_MARKS: &str = "시군구읍면동로길리";

pub struct Grid {
    w: i32,
    h: i32,
    /// 세로 칸막이 선인 픽셀
    wall: Vec<bool>,
    /// 짧은 세로선까지 넣은 것 (글자칸 줄 찾기용)
    short: Vec<bool>,
    /// 쪽 표준 줄 높이
    unit: f32,
}

impl Grid {
    pub fn new(img: &RgbImage, std_h: f32) -> Self {
        let (w, h) = (img.width() as i32, img.height() as i32);
        let luma: Vec<u8> = img
            .pixels()
            .map(|p| ((299 * u32::from(p.0[0]) + 587 * u32::from(p.0[1]) + 114 * u32::from(p.0[2])) / 1000) as u8)
            .collect();
        let at = |x: i32, y: i32| {
            if x < 0 || x >= w {
                255
            } else {
                u32::from(luma[(y * w + x) as usize])
            }
        };
        let dark = |x: i32, y: i32| {
            let l = at(x, y);
            l < LINE_LUMA
                || (l < FAINT_LUMA && at(x - 4, y) >= l + FAINT_STEP && at(x + 4, y) >= l + FAINT_STEP)
        };
        let need = (RULE_LEN_H * std_h).ceil().max(8.0) as i32;
        let need_short = (BOX_LEN_H * std_h).ceil().max(8.0) as i32;
        let mut wall = vec![false; luma.len()];
        let mut short = vec![false; luma.len()];
        for x in 0..w {
            let mut y = 0;
            while y < h {
                let a = y;
                while y < h && dark(x, y) {
                    y += 1;
                }
                if y - a >= need {
                    (a..y).for_each(|i| wall[(i * w + x) as usize] = true);
                }
                if y - a >= need_short {
                    (a..y).for_each(|i| short[(i * w + x) as usize] = true);
                }
                y += 1;
            }
        }
        Grid {
            w,
            h,
            wall,
            short,
            unit: std_h,
        }
    }

    fn on(&self, map: &[bool], x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && x < self.w && y < self.h && map[(y * self.w + x) as usize]
    }

    /// `x0..x1` 사이에서 높이 `y`의 줄을 가로지르는 칸막이 선의 x (왼쪽부터)
    pub fn walls(&self, x0: f32, x1: f32, y: f32) -> Vec<f32> {
        self.walls_in(&self.wall, x0, x1, y)
    }

    fn walls_in(&self, map: &[bool], x0: f32, x1: f32, y: f32) -> Vec<f32> {
        let (y, d) = (y as i32, (0.3 * self.unit) as i32);
        let hit = |x: i32| self.on(map, x, y) && self.on(map, x, y - d) && self.on(map, x, y + d);
        let max_w = (RULE_WIDTH_H * self.unit).max(6.0) as i32;
        let mut out = Vec::new();
        let mut x = x0.max(0.0) as i32;
        let end = (x1 as i32).min(self.w);
        while x < end {
            if !hit(x) {
                x += 1;
                continue;
            }
            let a = x;
            while x < self.w && hit(x) {
                x += 1;
            }
            // 넓은 어두운 곳(그림자·음영)은 선이 아니다
            if x - a <= max_w {
                out.push((a + x) as f32 / 2.0);
            }
        }
        out
    }

    /// 칸막이 선의 x. 붙어 있는 선(글자칸의 오른쪽 선과 다음 칸의 왼쪽 선)은 하나로 본다
    fn merged_walls(&self, map: &[bool], x0: f32, x1: f32, y: f32) -> Vec<f32> {
        let mut ws: Vec<f32> = Vec::new();
        for x in self.walls_in(map, x0, x1, y) {
            match ws.last() {
                Some(&p) if x - p < 0.5 * self.unit => {}
                _ => ws.push(x),
            }
        }
        ws
    }

    /// 네모 글자칸의 가로 범위: 한 칸 건너 선 간격(칸 폭 + 칸 사이 틈)이 일정하게 이어진 구간.
    ///
    /// 칸 사이에 틈이 있는 양식은 선 간격이 "칸 폭, 틈, 칸 폭, 틈"으로 번갈아 나와서 이웃 간격끼리는 같지 않다.
    /// 한 칸 건너 간격은 칸이 붙어 있든 떨어져 있든 일정하다. 앞의 선 두 개까지는 이름 칸의 칸막이일 수 있어 건너뛴다.
    /// 주민번호 가운데의 "-" 자리처럼 한 번 끊겨도 같은 간격의 칸이 곧 이어지면 한 구간이다
    fn box_span(&self, ws: &[f32]) -> Option<(f32, f32)> {
        let n = ws.len();
        for start in 0..3usize.min(n) {
            if start + 4 >= n {
                break;
            }
            let pitch = ws[start + 2] - ws[start];
            if pitch > BOX_PITCH_MAX_H * self.unit || pitch < BOX_PITCH_MIN_H * self.unit {
                continue;
            }
            let ok = |i: usize| i + 2 < n && ((ws[i + 2] - ws[i]) - pitch).abs() <= 0.12 * pitch;
            let (mut i, mut end) = (start, start);
            loop {
                while ok(i) {
                    i += 1;
                }
                if i == start {
                    break;
                }
                end = i + 1;
                let next = (end + 1..(end + 3).min(n))
                    .find(|&j| ok(j) && ok(j + 1) && ws[j] - ws[end] <= 2.5 * pitch);
                match next {
                    Some(j) => i = j,
                    None => break,
                }
            }
            if end - start >= 4 {
                return Some((ws[start], ws[end]));
            }
        }
        None
    }

    /// 칸 이름 뒤 `from`에서 `reach`까지 안에 있는 네모 글자칸 줄의 사각형 [x0, y0, x1, y1].
    /// 한 글자씩 적는 칸이라 OCR이 칸마다 한 글자짜리 줄로 읽는다 — 줄 전체가 값 칸 하나다
    pub fn box_row(&self, from: f32, y: f32, reach: f32) -> Option<[f32; 4]> {
        let (x0, x1) = self.box_span(&self.walls_in(&self.short, from, reach, y))?;
        // 세로 범위: 구간 안쪽의 선(글자칸의 선)을 위아래로 따라간다.
        // 구간의 첫 선은 이름 칸의 칸막이일 수 있고, 그 선은 위아래 줄까지 이어져 있다
        let wx = self
            .walls_in(&self.short, x0 + 0.5 * self.unit, x1, y)
            .first()
            .copied()? as i32;
        let col = |yy: i32| (wx - 1..=wx + 1).any(|x| self.on(&self.short, x, yy));
        let top = (0..y as i32).rev().find(|&yy| !col(yy)).map_or(0, |yy| yy + 1);
        let bottom = (y as i32..self.h).find(|&yy| !col(yy)).unwrap_or(self.h);
        // 글자칸은 낮다. 여러 줄에 걸친 선은 폭이 같은 표의 열이다 (임금 대장의 달마다 적는 칸)
        ((bottom - top) as f32 <= BOX_HEIGHT_MAX_H * self.unit)
            .then_some([x0, top as f32, x1, bottom as f32])
    }

    /// 칸 이름 뒤 `from`에서 시작하는 값 자리의 오른쪽 끝 `x1`을 칸 안으로 줄인다.
    ///
    /// 값 칸은 칸 이름 칸과 그 옆 칸 하나까지다 → 둘째 선에서 끊는다. 옆 칸이 값을 적기에 좁으면 첫 선에서 끊는다
    ///
    /// 한 글자씩 적는 네모 글자칸(같은 폭의 좁은 칸이 셋 넘게 이어짐)은 통째로 값 칸 하나다.
    pub fn clip_right(&self, from: f32, y: f32, x1: f32) -> f32 {
        // 글자칸 줄이 있으면 그 끝까지가 값 칸 (짧은 선으로 찾는다)
        if let Some(row) = self.box_row(from, y, x1) {
            return row[2];
        }
        let ws = self.merged_walls(&self.wall, from, x1, y);
        let Some(&first) = ws.first() else {
            return x1;
        };
        let room = MIN_VALUE_CELL_H * self.unit;
        // 칸 이름 뒤 같은 칸에 자리가 넉넉해도 첫 선에서 끊지 않는다 — 이름 칸이 넓고 값은 옆 칸에 적는 표가 있다
        // (개발용 세트 dev5_s53 s53_0035: "생년월일" 칸이 줄 높이의 11배 폭이고 값은 선 건너에 있어 유출)
        let next = ws.get(1).copied().unwrap_or(x1);
        if next - first < room { first } else { next }
    }
}

fn digits(text: &str) -> usize {
    text.chars().filter(char::is_ascii_digit).count()
}

/// 사람 이름일 수 있는 글인가: 한글 두세 자(두 글자 성이면 네 자)이고 흔한 성으로 시작하거나, 로마자 이름
fn name_shaped(text: &str) -> bool {
    let cs: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    let hangul = cs.iter().all(|c| ('가'..='힣').contains(c));
    let latin = cs.iter().all(|c| c.is_ascii_alphabetic() || matches!(c, '-' | '.'));
    let core: String = cs.iter().collect();
    match cs.len() {
        2 | 3 if hangul => SURNAMES.contains(cs[0]),
        4 if hangul => SURNAMES2.iter().any(|s| core.starts_with(s)),
        3..=30 if latin => true,
        _ => false,
    }
}

/// 값 뒤에 붙은 괄호 덧말("(서명 또는 인)")을 뗀 글
pub fn before_paren(text: &str) -> &str {
    text.split(['(', '（']).next().unwrap_or(text).trim()
}

/// 칸막이 선 건너 옆 칸의 글이 이 라벨의 값일 수 있는가.
///
/// 또렷하게 읽힌 인쇄 글자인데 값의 모양이 아니면 다른 칸의 이름(머리글)이다.
/// 흐리게 읽힌 글(손글씨·잘못 읽은 값)은 값일 수 있으니 그대로 둔다.
pub fn value_like(label: Label, text: &str, confidence: f32) -> bool {
    // 숫자가 든 글은 머리글이 아니라 적힌 값이다. 이름 칸에 이름과 전화번호가 붙어 읽힌 줄도 여기에 든다
    // (개발용 세트 dev2_s45 s45_0036: "비상연락처" 옆 칸이 "오수친()0109021-2143"으로 읽힘)
    if confidence < PRINTED_CONF || digits(text) >= 2 {
        return true;
    }
    match label {
        Label::Name => {
            name_shaped(before_paren(text))
                || text.split_whitespace().next().is_some_and(name_shaped)
        }
        Label::Address => text.chars().filter(|c| ADDRESS_MARKS.contains(*c)).count() >= 2,
        Label::Email => text.contains('@'),
        Label::Rrn
        | Label::Frn
        | Label::Passport
        | Label::DriverLicense
        | Label::Phone
        | Label::Account
        | Label::BizNo
        | Label::EmpId => false,
        // 숫자를 글자로 잘못 읽은 날짜("I99O년 3월")도 값이다
        Label::BirthDate => text.chars().any(|c| "년월일".contains(c)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    /// 세로선이 x=200·280·600 에 있는 표 한 줄 (y 20~140), 줄 높이 30
    fn table() -> Grid {
        let mut img = RgbImage::from_pixel(800, 160, Rgb([255, 255, 255]));
        for y in 20..140 {
            for x in [200, 280, 600] {
                img.put_pixel(x, y, Rgb([0, 0, 0]));
            }
        }
        // 넓은 어두운 곳 (그림자) — 선이 아니다
        for y in 20..140 {
            for x in 700..760 {
                img.put_pixel(x, y, Rgb([60, 60, 60]));
            }
        }
        // 짧은 세로획 (글자) — 선이 아니다
        for y in 60..90 {
            img.put_pixel(400, y, Rgb([0, 0, 0]));
        }
        Grid::new(&img, 30.0)
    }

    #[test]
    fn walls_are_long_thin_vertical_lines() {
        let g = table();
        assert_eq!(g.walls(0.0, 800.0, 80.0), vec![200.5, 280.5, 600.5]);
        assert!(g.walls(0.0, 800.0, 150.0).is_empty());
    }

    #[test]
    fn value_area_stops_at_the_cell_border() {
        let g = table();
        // 칸 이름이 x=190에서 끝남: 옆 칸(200~280)은 좁아서 값 칸이 아니다 → 첫 선에서 끊음
        assert_eq!(g.clip_right(190.0, 80.0, 700.0), 200.5);
        // 칸 이름이 x=270에서 끝남: 옆 칸(280~600)이 값 칸 → 둘째 선에서 끊음
        assert_eq!(g.clip_right(270.0, 80.0, 700.0), 600.5);
        // 칸 이름 뒤 같은 칸에 자리가 넉넉해도 옆 칸 하나까지 본다 (옆에 선이 더 없으면 원래 끝까지)
        assert_eq!(g.clip_right(300.0, 80.0, 700.0), 700.0);
        // 선이 없는 줄은 그대로
        assert_eq!(g.clip_right(100.0, 150.0, 700.0), 700.0);
    }

    #[test]
    fn a_row_of_character_boxes_is_one_value_cell() {
        // 칸 이름 칸의 끝(x=100) 뒤로 폭 50짜리 글자칸 다섯 개 (칸 사이 6픽셀), 줄 높이 30
        let mut img = RgbImage::from_pixel(600, 160, Rgb([255, 255, 255]));
        let mut xs = vec![100];
        for i in 0..5 {
            xs.push(106 + 56 * i);
            xs.push(156 + 56 * i);
        }
        // 글자칸의 선은 짧다: 높이 50 (줄 높이의 1.7배)
        for y in 55..105 {
            for &x in &xs {
                img.put_pixel(x, y, Rgb([0, 0, 0]));
            }
        }
        let g = Grid::new(&img, 30.0);
        // 짧은 선은 칸막이 선이 아니다 (값 자리를 끊지 않는다)
        assert!(g.walls(0.0, 600.0, 80.0).is_empty());
        // 좁은 칸이지만 머리글 칸이 아니라 글자칸이므로 마지막 칸까지 값 자리다
        assert!(g.clip_right(90.0, 80.0, 590.0) > 370.0);
        // 글자칸 줄 전체가 사각형 하나 (세로는 선이 그어진 y 20~140)
        let row = g.box_row(90.0, 80.0, 590.0).unwrap();
        assert!(row[0] < 110.0 && row[2] > 370.0, "{row:?}");
        assert_eq!((row[1], row[3]), (55.0, 105.0));
        // 글자칸이 없는 표에서는 없다
        assert!(table().box_row(190.0, 80.0, 700.0).is_none());
    }

    #[test]
    fn printed_headers_are_not_values() {
        // 또렷한 인쇄 글자: 값의 모양일 때만 값
        assert!(!value_like(Label::Name, "기본공제", 0.99));
        assert!(!value_like(Label::Name, "근무처명", 0.99));
        assert!(value_like(Label::Name, "홍길동", 0.99));
        assert!(value_like(Label::Name, "남궁민수", 0.99));
        assert!(value_like(Label::Name, "HONG GILDONG", 0.99));
        // 이름 뒤에 다른 글이 붙어 읽힌 줄
        assert!(value_like(Label::Name, "오수친()0109021-2143", 0.99));
        assert!(value_like(Label::Name, "홍길동 (서명 또는 인)", 0.99));
        assert!(value_like(Label::BirthDate, "I99O년 3월", 0.99));
        assert!(!value_like(Label::BirthDate, "종사 업무", 0.99));
        assert!(!value_like(Label::Rrn, "부녀자", 0.99));
        assert!(value_like(Label::Rrn, "900101-1234567", 0.99));
        assert!(!value_like(Label::Phone, "전자우편", 0.99));
        assert!(value_like(Label::Address, "서울시 중구 세종대로 1", 0.99));
        assert!(!value_like(Label::Address, "사업장 명칭", 0.99));
        // 흐리게 읽힌 글은 값일 수 있다
        assert!(value_like(Label::Name, "기본공제", 0.5));
    }
}
