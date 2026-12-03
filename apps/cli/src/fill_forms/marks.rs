//! 칸 이름 없이 모양만 보고 채우는 것: "년 월 일" 빈칸, 체크칸, 네모 글자칸, 서명.

use image::RgbImage;
use synth::render::{FontKind, Fonts};

use super::fields::Values;
use super::page::{Glyph, PageMap};
use super::place::{LabelHit, blank};
use super::{Fill, MAX_PX, MIN_PX, Style, draw_text, text_width};

/// 빈칸이 좁을 때 글자를 줄여 보는 배율
const SHRINK: [f32; 3] = [1.0, 0.85, 0.7];
/// 서명 표시로 보는 글 (공백 없이)
const SIGN_MARKS: [&str; 5] = ["(서명또는인)", "(서명또는날인)", "(서명또는도장)", "(서명)", "(인)"];
/// 네모 글자칸으로 보는 최소 개수
const MIN_BOXES: usize = 3;

const SIGN: Style = Style {
    font: FontKind::Brush,
    color: [15, 15, 45],
    name: "sign",
};

fn gap(a: &Glyph, b: &Glyph) -> f32 {
    b.rect[0] - a.rect[2]
}

/// 빈 구간 `x0..x1`의 오른쪽 끝에 맞춰 글을 그린다. 들어가지 않으면 `None`
fn draw_in_slot(
    img: &mut RgbImage,
    fonts: &Fonts,
    style: Style,
    slot: (f32, f32),
    cy: f32,
    h: f32,
    text: &str,
) -> Option<[i32; 4]> {
    SHRINK.iter().find_map(|s| {
        let px = (0.95 * h).clamp(MIN_PX, MAX_PX) * s;
        let w = text_width(fonts, style, px, text);
        let x = slot.1 - 0.15 * h - w;
        let r = [
            (x - 0.1 * h) as i32,
            (cy - 0.6 * px) as i32,
            (x + w) as i32 + 1,
            (cy + 0.6 * px) as i32,
        ];
        (r[0] as f32 >= slot.0 && blank(img, r)).then(|| {
            draw_text(img, fonts, style, px, x, cy, text);
            r
        })
    })
}

/// "    년    월    일" 처럼 비워 둔 날짜에 숫자를 적는다
pub fn fill_dates(
    img: &mut RgbImage,
    fonts: &Fonts,
    style: Style,
    map: &PageMap,
    values: &mut Values,
) -> Vec<Fill> {
    let mut fills = Vec::new();
    for line in map.rows() {
        let mut i = 0;
        while i + 2 < line.len() {
            let (y, m, d) = (line[i], line[i + 1], line[i + 2]);
            let h = y.height();
            let wide = |a: &Glyph, b: &Glyph| gap(a, b) >= h && gap(a, b) < 8.0 * h;
            let blanks = y.c == '년' && m.c == '월' && d.c == '일' && wide(y, m) && wide(m, d);
            if !blanks {
                i += 1;
                continue;
            }
            i += 3;
            // 연도 자리: 앞 글자와 "년" 사이. 줄의 첫 글자면 글자 높이의 세 배만큼 본다
            let left = match line[..i - 3].last() {
                Some(p) => (p.rect[2] + 0.1 * h).max(y.rect[0] - 3.2 * h),
                None => y.rect[0] - 3.2 * h,
            };
            if y.rect[0] - left < h {
                continue;
            }
            let date = values.next_date();
            let cy = y.center().1;
            // 연도 자리가 좁으면 두 자리로 적는다
            let year_slot = (left, y.rect[0]);
            let year = draw_in_slot(img, fonts, style, year_slot, cy, h, &date.year.to_string())
                .or_else(|| {
                    let short = format!("{:02}", date.year % 100);
                    draw_in_slot(img, fonts, style, year_slot, cy, h, &short)
                });
            let parts = [
                ((y.rect[2], m.rect[0]), date.month.to_string()),
                ((m.rect[2], d.rect[0]), date.day.to_string()),
            ];
            let rects: Vec<[i32; 4]> = year
                .into_iter()
                .chain(
                    parts
                        .iter()
                        .filter_map(|(slot, text)| draw_in_slot(img, fonts, style, *slot, cy, h, text)),
                )
                .collect();
            if let (Some(a), Some(b)) = (rects.first(), rects.last()) {
                fills.push(Fill {
                    label: "NONE",
                    value: format!("{}년 {}월 {}일", date.year, date.month, date.day),
                    rect: [a[0], a[1].min(b[1]), d.rect[2] as i32, a[3].max(b[3])],
                });
            }
        }
    }
    fills
}

/// "제      호", "(    )일간" 처럼 숫자만 비워 둔 곳에 번호를 적는다
pub fn fill_numbers(
    img: &mut RgbImage,
    fonts: &Fonts,
    style: Style,
    map: &PageMap,
    values: &mut Values,
) -> Vec<Fill> {
    let mut fills = Vec::new();
    for line in map.rows() {
        for (i, pair) in line.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            let h = a.height();
            let days = a.c == '(' && b.c == ')' && line.get(i + 2).is_some_and(|n| n.c == '일');
            let serial = a.c == '제' && b.c == '호';
            if !(days || serial) || gap(a, b) < 1.5 * h {
                continue;
            }
            let text = if days {
                (3 + values.index(28)).to_string()
            } else {
                (100 + values.index(89_900)).to_string()
            };
            let slot = (a.rect[2], b.rect[0]);
            if let Some(rect) = draw_in_slot(img, fonts, style, slot, a.center().1, h, &text) {
                fills.push(Fill {
                    label: "NONE",
                    value: text,
                    rect,
                });
            }
        }
    }
    fills
}

/// 굵은 선분을 그린다
fn stroke(img: &mut RgbImage, a: (f32, f32), b: (f32, f32), thick: f32, color: [u8; 3]) {
    let steps = ((b.0 - a.0).abs().max((b.1 - a.1).abs()) as i32).max(1);
    let r = (thick / 2.0).ceil() as i32;
    for s in 0..=steps {
        let t = s as f32 / steps as f32;
        let (cx, cy) = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
        for dy in -r..=r {
            for dx in -r..=r {
                let (x, y) = (cx as i32 + dx, cy as i32 + dy);
                let far = (dx * dx + dy * dy) as f32 > (thick / 2.0).powi(2) + 0.5;
                if far || x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
                    continue;
                }
                img.put_pixel(x as u32, y as u32, image::Rgb(color));
            }
        }
    }
}

/// 체크칸 목록: "[  ]" 와 "□". 안내문("※ [ ]에는 …") 속의 것은 뺀다
fn check_boxes(map: &PageMap) -> Vec<[f32; 4]> {
    let mut out = Vec::new();
    for line in map.rows() {
        if line[0].c == '※' {
            continue;
        }
        for (i, g) in line.iter().copied().enumerate() {
            if matches!(g.c, '□' | '☐') {
                out.push(g.rect);
                continue;
            }
            let Some(close) = line.get(i + 1).copied().filter(|n| n.c == ']') else {
                continue;
            };
            let explained = line.get(i + 2).is_some_and(|n| n.c == '에');
            if matches!(g.c, '[' | '［') && gap(g, close) >= 0.15 * g.height() && !explained {
                out.push([g.rect[2], g.rect[1], close.rect[0], g.rect[3]]);
            }
        }
    }
    out
}

/// 체크칸 묶음마다 하나씩 표시한다. 위아래로 이어진 줄의 체크칸은 한 묶음(하나만 고르는 질문)으로 본다
pub fn fill_checks(img: &mut RgbImage, style: Style, map: &PageMap, values: &mut Values) -> Vec<Fill> {
    let mut boxes = check_boxes(map);
    boxes.sort_by(|a, b| (a[1], a[0]).partial_cmp(&(b[1], b[0])).unwrap_or(std::cmp::Ordering::Equal));
    let mut fills = Vec::new();
    for group in boxes.chunk_by(|a, b| b[1] - a[1] <= 1.7 * (a[3] - a[1])) {
        let r = group[values.index(group.len())];
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        let cy = (r[1] + r[3]) / 2.0;
        let (p0, p1, p2) = (
            (r[0] + 0.15 * w, cy),
            (r[0] + 0.42 * w, r[3] - 0.18 * h),
            (r[2] - 0.02 * w, r[1] + 0.08 * h),
        );
        let thick = (0.1 * h).max(2.5);
        stroke(img, p0, p1, thick, style.color);
        stroke(img, p1, p2, thick, style.color);
        fills.push(Fill {
            label: "NONE",
            value: "✔".to_string(),
            rect: [r[0] as i32, r[1] as i32, r[2] as i32, r[3] as i32],
        });
    }
    fills
}

/// "(서명 또는 인)" 옆에 손글씨 서명을 그린다. 옆에 자리가 없으면 그 글 위에 겹쳐 쓴다
pub fn fill_signatures(
    img: &mut RgbImage,
    fonts: &Fonts,
    map: &PageMap,
    values: &mut Values,
    names: &[Fill],
) -> Vec<Fill> {
    let mut fills = Vec::new();
    for seg in map.segs() {
        let total = seg.text.chars().count() as f32;
        let Some(mark) = SIGN_MARKS.iter().find(|m| seg.text.ends_with(**m)) else {
            continue;
        };
        // 서명 표시가 덩어리의 뒷부분이면 그 부분의 왼쪽 끝을 글자 수로 어림한다
        let share = mark.chars().count() as f32 / total;
        let x0 = seg.rect[2] - (seg.rect[2] - seg.rect[0]) * share;
        let h = seg.rect[3] - seg.rect[1];
        let cy = (seg.rect[1] + seg.rect[3]) / 2.0;
        // 같은 줄 왼쪽에 적은 성명이 있으면 그 사람이 서명한다
        let beside_name = names
            .iter()
            .filter(|f| f.label == "NAME" && (f.rect[2] as f32) <= x0)
            .filter(|f| ((f.rect[1] + f.rect[3]) as f32 / 2.0 - cy).abs() <= 2.0 * h)
            .max_by_key(|f| f.rect[2]);
        let name = match beside_name {
            Some(f) => f.value.clone(),
            None => values.signer(),
        };
        let px = (1.5 * h).clamp(30.0, 60.0);
        let w = text_width(fonts, SIGN, px, &name);
        let beside = x0 - 0.3 * h - w;
        // 서명은 위아래 선에 조금 걸쳐도 되니 글자 줄의 가운데 띠만 비어 있으면 된다
        let free = [beside as i32, (cy - 0.3 * px) as i32, (x0 - 0.2 * h) as i32, (cy + 0.3 * px) as i32];
        let x = if blank(img, free) {
            beside
        } else {
            (x0 + seg.rect[2] - w) / 2.0
        };
        draw_text(img, fonts, SIGN, px, x, cy, &name);
        fills.push(Fill {
            label: "SIGNATURE",
            value: name,
            rect: [x as i32, (cy - 0.6 * px) as i32, (x + w) as i32 + 1, (cy + 0.6 * px) as i32],
        });
    }
    fills
}

/// 칸 이름 오른쪽에 한 줄로 늘어선 네모 글자칸 (여권 신청서의 성명·주민번호 칸)
pub fn char_boxes(map: &PageMap, hit: &LabelHit) -> Vec<[i32; 4]> {
    let Some(cell) = map.cell_of(hit.rect) else {
        return Vec::new();
    };
    let h = hit.height();
    let cy = hit.center_y() as i32;
    // 줄의 다음 글자에서 멈춘다. 주민번호 가운데의 "-"는 넘어간다
    let stop = map
        .glyphs
        .iter()
        .filter(|g| !"-–‐―".contains(g.c) && g.rect[0] > hit.rect[2])
        .filter(|g| g.rect[1] < cy as f32 && g.rect[3] > cy as f32)
        .map(|g| g.rect[0] as i32)
        .min()
        .unwrap_or(map.w);
    let mut out: Vec<[i32; 4]> = Vec::new();
    let mut x = cell[2];
    while x < stop {
        if map.is_line(x, cy) {
            x += 1;
            continue;
        }
        let a = x;
        while x < stop && !map.is_line(x, cy) {
            x += 1;
        }
        if x >= stop {
            break;
        }
        let xm = (a + x) / 2;
        let top = (0..cy).rev().find(|&y| map.is_line(xm, y)).map_or(0, |y| y + 1);
        let bottom = (cy..map.h).find(|&y| map.is_line(xm, y)).unwrap_or(map.h);
        let b = [a, top, x, bottom];
        let (bw, bh) = ((x - a) as f32, (bottom - top) as f32);
        let square = bw >= 0.7 * h && bh >= 0.7 * h && bh <= 3.2 * h && (0.6..=1.7).contains(&(bw / bh));
        if square && map.glyphs_in(b).next().is_none() {
            out.push(b);
        }
    }
    // 높이가 다른 칸(글자칸 사이의 넓은 틈)은 뺀다
    let mut heights: Vec<i32> = out.iter().map(|b| b[3] - b[1]).collect();
    heights.sort_unstable();
    let mid = heights.get(heights.len() / 2).copied().unwrap_or(0);
    out.retain(|b| ((b[3] - b[1]) - mid).abs() * 8 <= mid);
    if out.len() >= MIN_BOXES { out } else { Vec::new() }
}

/// 네모 글자칸에 한 글자씩 적는다
pub fn fill_char_boxes(
    img: &mut RgbImage,
    fonts: &Fonts,
    style: Style,
    hit: &LabelHit,
    boxes: &[[i32; 4]],
    values: &mut Values,
) -> Option<Fill> {
    let (value, chars) = values.make_boxed(hit.kind, boxes.len())?;
    let used = &boxes[..chars.len()];
    for (c, b) in chars.iter().zip(used) {
        let px = (0.62 * (b[3] - b[1]) as f32).clamp(MIN_PX, 48.0);
        let s = c.to_string();
        let w = text_width(fonts, style, px, &s);
        let (cx, cy) = ((b[0] + b[2]) as f32 / 2.0, (b[1] + b[3]) as f32 / 2.0);
        draw_text(img, fonts, style, px, cx - w / 2.0, cy, &s);
    }
    let (first, last) = (used.first()?, used.last()?);
    Some(Fill {
        label: hit.kind.label(),
        value,
        rect: [first[0], first[1], last[2], last[3]],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr::{OcrLine, OcrPage};

    /// 글자마다 폭·높이 20, 글자 사이 20 (y는 줄마다 다르게)
    fn line(text: &str, y: f32) -> OcrLine {
        let boxes: Vec<[f32; 4]> = (0..text.chars().count())
            .map(|i| [40.0 * i as f32, y, 40.0 * i as f32 + 20.0, y + 20.0])
            .collect();
        OcrLine {
            text: text.to_string(),
            confidence: 1.0,
            poly: [[0.0, y], [400.0, y], [400.0, y + 20.0], [0.0, y + 20.0]],
            char_boxes: boxes,
        }
    }

    #[test]
    fn check_boxes_skip_the_instruction_line() {
        let img = RgbImage::from_pixel(400, 200, image::Rgb([255, 255, 255]));
        let page = OcrPage {
            width: 400,
            height: 200,
            lines: vec![line("[]예[]아니오", 10.0), line("※[]에는", 60.0), line("□가□나", 110.0)],
            replaced: Vec::new(),
        };
        let map = PageMap::new(&img, &page);
        let boxes = check_boxes(&map);
        // 첫 줄의 "[ ]" 둘과 셋째 줄의 "□" 둘. 안내문 줄의 것은 뺀다
        assert_eq!(boxes.len(), 4);
        assert_eq!(boxes[0], [20.0, 10.0, 40.0, 30.0]);
    }
}
