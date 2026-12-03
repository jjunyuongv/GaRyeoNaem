//! 쪽의 선과 글자 지도. 표의 칸을 구해서 값을 어느 칸에 적을지 정할 때 쓴다.

use image::RgbImage;
use ocr::OcrPage;

use super::place::{LabelHit, is_ink};

/// 글자 상자 안에서도 이보다 길게 이어진 잉크는 선으로 본다 (글자 상자가 칸막이 선에 걸친 경우)
const LONG_RUN: i32 = 45;
/// 칸의 끝을 찾을 때 함께 보는 옆 픽셀 수. 점선의 틈으로 새지 않게 한다
const BAND: i32 = 3;
/// 글자 사이가 줄 높이의 이 배수보다 벌어지면 다른 덩어리로 본다
const GAP: f32 = 0.8;

/// 쪽의 글자 하나 (공백 제외)
pub struct Glyph {
    pub c: char,
    pub rect: [f32; 4],
    /// 몇 번째 줄의 글자인가
    pub line: usize,
}

impl Glyph {
    pub fn center(&self) -> (f32, f32) {
        (
            (self.rect[0] + self.rect[2]) / 2.0,
            (self.rect[1] + self.rect[3]) / 2.0,
        )
    }

    pub fn height(&self) -> f32 {
        self.rect[3] - self.rect[1]
    }
}

/// 한 줄 안에서 붙어 있는 글자 덩어리
pub struct Seg {
    pub text: String,
    pub rect: [f32; 4],
}

pub struct PageMap {
    pub w: i32,
    pub h: i32,
    /// 선(표의 칸막이, 네모 칸)인 픽셀
    line: Vec<bool>,
    pub glyphs: Vec<Glyph>,
}

fn inside(r: [i32; 4], p: (f32, f32)) -> bool {
    p.0 >= r[0] as f32 && p.0 < r[2] as f32 && p.1 >= r[1] as f32 && p.1 < r[3] as f32
}

impl PageMap {
    pub fn new(img: &RgbImage, page: &OcrPage) -> Self {
        let (w, h) = (img.width() as i32, img.height() as i32);
        let at = |x: i32, y: i32| (y * w + x) as usize;
        let ink: Vec<bool> = (0..h)
            .flat_map(|y| (0..w).map(move |x| is_ink(img, x, y)))
            .collect();
        // 가로·세로로 길게 이어진 잉크
        let mut long = vec![false; ink.len()];
        for y in 0..h {
            let mut x = 0;
            while x < w {
                let a = x;
                while x < w && ink[at(x, y)] {
                    x += 1;
                }
                if x - a >= LONG_RUN {
                    (a..x).for_each(|i| long[at(i, y)] = true);
                }
                x += 1;
            }
        }
        for x in 0..w {
            let mut y = 0;
            while y < h {
                let a = y;
                while y < h && ink[at(x, y)] {
                    y += 1;
                }
                if y - a >= LONG_RUN {
                    (a..y).for_each(|i| long[at(x, i)] = true);
                }
                y += 1;
            }
        }
        let mut glyphs = Vec::new();
        for (li, line) in page.lines.iter().enumerate() {
            for (c, rect) in line.text.chars().zip(line.char_boxes.iter().copied()) {
                if !c.is_whitespace() {
                    glyphs.push(Glyph { c, rect, line: li });
                }
            }
        }
        let mut text = vec![false; ink.len()];
        for g in &glyphs {
            let (x0, x1) = ((g.rect[0] as i32 - 1).max(0), (g.rect[2] as i32 + 1).min(w - 1));
            let (y0, y1) = ((g.rect[1] as i32 - 1).max(0), (g.rect[3] as i32 + 1).min(h - 1));
            for y in y0..=y1 {
                for x in x0..=x1 {
                    text[at(x, y)] = true;
                }
            }
        }
        let line = (0..ink.len())
            .map(|i| ink[i] && (!text[i] || long[i]))
            .collect();
        PageMap { w, h, line, glyphs }
    }

    pub fn is_line(&self, x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && x < self.w && y < self.h && self.line[(y * self.w + x) as usize]
    }

    /// 세로선을 만났나 (가로로 움직이며 본다)
    fn wall_v(&self, x: i32, y: i32) -> bool {
        (y - BAND..=y + BAND).any(|yy| self.is_line(x, yy))
    }

    /// 가로선을 만났나 (세로로 움직이며 본다)
    fn wall_h(&self, x: i32, y: i32) -> bool {
        (x - BAND..=x + BAND).any(|xx| self.is_line(xx, y))
    }

    /// 점 하나를 품은 칸 [x0, y0, x1, y1]. 선이 없는 쪽은 쪽의 끝까지다
    pub fn cell_at(&self, x: i32, y: i32) -> Option<[i32; 4]> {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || self.wall_v(x, y) || self.wall_h(x, y) {
            return None;
        }
        let x0 = (0..x).rev().find(|&i| self.wall_v(i, y)).map_or(0, |i| i + 1);
        let x1 = (x..self.w).find(|&i| self.wall_v(i, y)).unwrap_or(self.w);
        let y0 = (0..y).rev().find(|&i| self.wall_h(x, i)).map_or(0, |i| i + 1);
        let y1 = (y..self.h).find(|&i| self.wall_h(x, i)).unwrap_or(self.h);
        Some([x0, y0, x1, y1])
    }

    /// 가운데가 사각형 안에 있는 글자
    pub fn glyphs_in(&self, r: [i32; 4]) -> impl Iterator<Item = &Glyph> {
        self.glyphs.iter().filter(move |g| inside(r, g.center()))
    }

    /// 칸 `c`의 오른쪽 선을 넘어 바로 옆에 있는 칸
    fn cell_right_of(&self, c: [i32; 4], y: i32) -> Option<[i32; 4]> {
        let mut x = c[2];
        while x < self.w && x - c[2] < 14 && self.wall_v(x, y) {
            x += 1;
        }
        self.cell_at(x + 3, y)
    }

    /// 글이 든 칸 (다른 글자가 함께 있어도 된다)
    pub fn cell_of(&self, rect: [f32; 4]) -> Option<[i32; 4]> {
        self.cell_at(
            ((rect[0] + rect[2]) / 2.0) as i32,
            ((rect[1] + rect[3]) / 2.0) as i32,
        )
    }

    /// 칸 이름이 든 칸. 그 칸에 이름 말고 다른 글자가 있으면 `None` (값도 같은 칸에 적는 서식)
    pub fn label_cell(&self, rect: [f32; 4]) -> Option<[i32; 4]> {
        let (cx, cy) = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
        let c = self.cell_at(cx as i32, cy as i32)?;
        // 이름 바로 앞의 번호·기호("⑧", "(")는 이름의 일부로 본다
        let lead = (1.5 * (rect[3] - rect[1])) as i32;
        let own = [
            rect[0] as i32 - lead,
            rect[1] as i32 - 2,
            rect[2] as i32 + 3,
            rect[3] as i32 + 3,
        ];
        self.glyphs_in(c)
            .all(|g| inside(own, g.center()))
            .then_some(c)
    }

    /// 칸 `c`의 아래(`down`) 또는 위 선을 넘어 바로 붙은 칸
    fn cell_next_to(&self, c: [i32; 4], down: bool) -> Option<[i32; 4]> {
        let x = (c[0] + c[2]) / 2;
        let (mut y, step) = if down { (c[3], 1) } else { (c[1] - 1, -1) };
        let from = y;
        while y >= 0 && y < self.h && (y - from).abs() < 14 && self.wall_h(x, y) {
            y += step;
        }
        self.cell_at(x, y + 3 * step)
    }

    /// 머리글이 위아래로 두세 개 쌓인 표에서 이 머리글의 값을 적을 칸들.
    ///
    /// 사람마다 두 줄을 쓰는 표가 그렇다: 머리글 칸이 "성명" / "주민등록번호"로 쌓여 있고,
    /// 그 아래 빈 칸은 첫째 줄이 성명, 둘째 줄이 주민등록번호 순서로 되풀이된다.
    pub fn stacked_rows(&self, rect: [f32; 4]) -> Option<Vec<[i32; 4]>> {
        let c = self.cell_of(rect)?;
        let same = |o: &[i32; 4]| (o[0] - c[0]).abs() <= 6 && (o[2] - c[2]).abs() <= 6;
        let has_text = |o: [i32; 4]| self.glyphs_in(o).next().is_some();
        let (mut up, mut cur) = (0usize, c);
        while let Some(a) = self.cell_next_to(cur, false).filter(|a| same(a) && has_text(*a)) {
            up += 1;
            cur = a;
            if up > 3 {
                return None;
            }
        }
        let (mut down, mut cur) = (0usize, c);
        let mut blank = None;
        while let Some(b) = self.cell_next_to(cur, true).filter(same) {
            if !has_text(b) {
                blank = Some(b);
                break;
            }
            down += 1;
            cur = b;
            if down > 3 {
                return None;
            }
        }
        let k = up + down + 1;
        if !(2..=3).contains(&k) {
            return None;
        }
        let mut out = Vec::new();
        let mut cur = blank?;
        for i in 0..24 {
            if has_text(cur) {
                break;
            }
            if i % k == up {
                out.push(cur);
            }
            match self.cell_next_to(cur, true).filter(same) {
                Some(b) => cur = b,
                None => break,
            }
        }
        Some(out)
    }

    /// 이름 칸의 오른쪽 옆 칸 (값을 적는 칸).
    ///
    /// `strict`면 이름 칸에 이름만 있어야 한다. 옆 칸은 이름 칸과 같은 줄이어야 한다 —
    /// 위아래로 훨씬 크면 칸이 아니라 표 바깥의 빈 곳이다.
    pub fn right_cell(&self, hit: &LabelHit, strict: bool) -> Option<[i32; 4]> {
        let c = if strict {
            self.label_cell(hit.rect)?
        } else {
            self.cell_of(hit.rect)?
        };
        let slack = (1.5 * hit.height()) as i32;
        self.cell_right_of(c, hit.center_y() as i32)
            .filter(|r| r[1] >= c[1] - slack && r[3] <= c[3] + slack)
    }

    /// 같은 높이에 있는 글자를 왼쪽부터 늘어놓은 줄 목록.
    ///
    /// PDF의 줄과 다르다: "년", "월", "일"이 PDF에 따로 들어 있어도 높이가 같으면 한 줄이다.
    pub fn rows(&self) -> Vec<Vec<&Glyph>> {
        let mut all: Vec<&Glyph> = self.glyphs.iter().collect();
        all.sort_by(|a, b| a.center().1.total_cmp(&b.center().1));
        let mut rows: Vec<Vec<&Glyph>> = Vec::new();
        for g in all {
            match rows.last_mut() {
                Some(r) if (g.center().1 - r[0].center().1).abs() < 0.4 * r[0].height().max(g.height()) => {
                    r.push(g);
                }
                _ => rows.push(vec![g]),
            }
        }
        for r in &mut rows {
            r.sort_by(|a, b| a.rect[0].total_cmp(&b.rect[0]));
        }
        rows
    }

    /// 한 줄 안에서 붙어 있는 글자 덩어리 목록
    pub fn segs(&self) -> Vec<Seg> {
        let mut out: Vec<Seg> = Vec::new();
        let mut prev: Option<&Glyph> = None;
        for g in &self.glyphs {
            let joined = prev.is_some_and(|p| {
                p.line == g.line && g.rect[0] - p.rect[2] <= GAP * p.height().max(g.height())
            });
            match out.last_mut() {
                Some(s) if joined => {
                    s.text.push(g.c);
                    s.rect = [
                        s.rect[0].min(g.rect[0]),
                        s.rect[1].min(g.rect[1]),
                        s.rect[2].max(g.rect[2]),
                        s.rect[3].max(g.rect[3]),
                    ];
                }
                _ => out.push(Seg {
                    text: g.c.to_string(),
                    rect: g.rect,
                }),
            }
            prev = Some(g);
        }
        out
    }

    /// 값을 적는 칸이 옆에 비어 있는데 아는 칸 이름이 아니어서 못 채운 글 (사전에 더할 후보)
    pub fn unknown_labels(&self, img: &RgbImage, hits: &[LabelHit]) -> Vec<String> {
        let known = |r: &[f32; 4]| {
            hits.iter()
                .any(|h| r[0] < h.rect[2] && h.rect[0] < r[2] && r[1] < h.rect[3] && h.rect[1] < r[3])
        };
        self.segs()
            .into_iter()
            .filter(|s| s.text.chars().count() <= 16 && !known(&s.rect))
            .filter(|s| {
                let cy = ((s.rect[1] + s.rect[3]) / 2.0) as i32;
                self.label_cell(s.rect)
                    .and_then(|c| self.cell_right_of(c, cy))
                    .is_some_and(|r| {
                        r[2] - r[0] > 40
                            && self.glyphs_in(r).next().is_none()
                            && super::place::blank(img, [r[0] + 2, r[1] + 2, r[2] - 2, r[3] - 2])
                    })
            })
            .map(|s| s.text)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr::OcrLine;

    /// 칸 셋이 나란한 표: x=20·200·500·780 에 세로선, y=20·100 에 가로선. 첫 칸에 글자 "성명"
    fn sample() -> (RgbImage, OcrPage) {
        let black = image::Rgb([0, 0, 0]);
        let mut img = RgbImage::from_pixel(800, 120, image::Rgb([255, 255, 255]));
        for x in 20..=780 {
            img.put_pixel(x, 20, black);
            img.put_pixel(x, 100, black);
        }
        for y in 20..=100 {
            for x in [20, 200, 500, 780] {
                img.put_pixel(x, y, black);
            }
        }
        // 글자 잉크 (선이 아니어야 한다)
        for y in 50..70 {
            for x in 80..120 {
                img.put_pixel(x, y, black);
            }
        }
        let line = OcrLine {
            text: "성명".to_string(),
            confidence: 1.0,
            poly: [[80.0, 50.0], [120.0, 50.0], [120.0, 70.0], [80.0, 70.0]],
            char_boxes: vec![[80.0, 50.0, 100.0, 70.0], [100.0, 50.0, 120.0, 70.0]],
        };
        let page = OcrPage {
            width: 800,
            height: 120,
            lines: vec![line],
            replaced: Vec::new(),
        };
        (img, page)
    }

    #[test]
    fn cells_follow_the_ruled_lines() {
        let (img, page) = sample();
        let map = PageMap::new(&img, &page);
        // 글자 잉크는 선이 아니고, 칸은 선에서 선까지다
        assert!(!map.is_line(90, 60) && map.is_line(200, 60));
        assert_eq!(map.cell_at(100, 60), Some([21, 21, 200, 100]));
        assert_eq!(map.cell_at(200, 60), None);
        let hit = LabelHit::new(super::super::fields::Kind::Name, [80.0, 50.0, 120.0, 70.0]);
        assert_eq!(map.right_cell(&hit, true), Some([201, 21, 500, 100]));
        assert_eq!(map.segs().len(), 1);
        assert_eq!(map.rows().len(), 1);
    }

    #[test]
    fn a_cell_with_other_text_is_not_a_label_cell() {
        let (img, mut page) = sample();
        // 같은 칸에 "(서명 또는 인)" 같은 다른 글자가 있다
        page.lines.push(OcrLine {
            text: "인".to_string(),
            confidence: 1.0,
            poly: [[160.0, 50.0], [180.0, 50.0], [180.0, 70.0], [160.0, 70.0]],
            char_boxes: vec![[160.0, 50.0, 180.0, 70.0]],
        });
        let map = PageMap::new(&img, &page);
        assert!(map.label_cell([80.0, 50.0, 120.0, 70.0]).is_none());
    }
}
