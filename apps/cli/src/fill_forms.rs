//! `pii-mask fill-forms` — 빈 서식 PDF에 가짜 값을 채워 테스트 그림을 만든다.
//!
//! 입력 폴더는 양식마다 하위 폴더를 두고 그 안에 PDF를 넣는다 (`data/law_forms_src/처방전/처방전.pdf`).
//! PDF의 글자 위치에서 "성명"·"주민등록번호" 같은 칸 이름을 찾고, 그 오른쪽이나 아래의 빈 자리에 값을 그린다.
//! 표의 선으로 칸을 구해서, 이름 칸에 이름만 있으면 값은 오른쪽 옆 칸에 그린다.
//! 표 머리글처럼 이름 칸에 자리가 없으면 가로선 하나를 넘어 바로 아래 칸에 그린다.
//! 칸 이름이 없어도 모양으로 알 수 있는 것은 따로 채운다: "년 월 일" 빈칸, 체크칸, 네모 글자칸, 서명.
//! 값을 하나도 못 채운 쪽(작성 방법 안내 등)은 내보내지 않는다.
//!
//! 출력은 `mask-files --input`에 그대로 넣을 수 있는 모양이다.
//!
//! ```text
//! <out>/처방전/처방전_1_p1.png      ← 인쇄 글씨
//! <out>/처방전/처방전_2_p1.png      ← 손글씨
//! <out>/answers.jsonl               ← 그림마다 채운 값의 종류·글·사각형
//! <out>/unfilled.txt                ← 못 채운 칸 (사전에 더할 칸 이름 후보)
//! ```
//!
//! 값은 모두 `synth::fake`가 만든 가짜다. 실제 사람의 정보는 쓰지 않는다.

mod fields;
mod marks;
mod page;
mod place;
mod texts;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use ab_glyph::{Font, PxScale, ScaleFont, point};
use anyhow::{Context, Result};
use image::RgbImage;
use serde::Serialize;
use synth::render::{FontKind, Fonts};

use fields::{Kind, Values};
use page::PageMap;
use place::{LabelHit, blank, cell_below, cell_below_from, find_labels, free_right, next_cell};

pub struct Options {
    pub input: PathBuf,
    pub out: PathBuf,
    pub seed: u64,
    /// 양식마다 만들 부수. 홀수 번째는 인쇄 글씨, 짝수 번째는 손글씨 ([`STYLES`]를 돌아가며 쓴다)
    pub copies: usize,
    /// PDF 하나에서 내보낼 쪽 수 상한
    pub max_pages: usize,
}

/// PDF 래스터 해상도 (run-images·mask-files와 같음)
const DPI: f32 = 200.0;
/// 값 글자 크기 범위 (픽셀, 200dpi에서 약 8~14pt)
const MIN_PX: f32 = 22.0;
const MAX_PX: f32 = 40.0;
/// 자리가 좁을 때 글자를 줄여 보는 배율
const SHRINK: [f32; 4] = [1.0, 0.9, 0.8, 0.7];
/// 칸 하나에 값을 뽑아 보는 횟수
const TRIES: usize = 3;
/// 값 칸 끝에 미리 찍혀 있는 단위
const UNITS: [&str; 7] = ["원", "명", "㎡", "m²", "개", "세", "호"];
/// 표 머리글 아래로 채우는 줄 수 (빈 칸이 이어질 때만)
const TABLE_ROWS: usize = 3;
/// 사람마다 여러 줄을 쓰는 표에서 채울 사람 수
const PEOPLE: usize = 3;
/// 표 칸 안에 넣을 때만 더 줄여 보는 배율
const CELL_SHRINK: [f32; 2] = [0.6, 0.5];

#[derive(Clone, Copy)]
struct Style {
    font: FontKind,
    color: [u8; 3],
    name: &'static str,
}

const TYPED: Style = Style {
    font: FontKind::Gothic,
    color: [20, 20, 20],
    name: "typed",
};
const HAND: Style = Style {
    font: FontKind::Pen,
    color: [25, 30, 70],
    name: "hand",
};
const TYPED_SERIF: Style = Style {
    font: FontKind::Myeongjo,
    color: [20, 20, 20],
    name: "typed",
};
const HAND_BLACK: Style = Style {
    font: FontKind::Pen,
    color: [30, 30, 30],
    name: "hand",
};
/// 부수마다 돌아가며 쓰는 글씨
const STYLES: [Style; 4] = [TYPED, HAND, TYPED_SERIF, HAND_BLACK];

#[derive(Serialize)]
struct Fill {
    label: &'static str,
    value: String,
    /// [x0, y0, x1, y1] — 쪽 그림 픽셀
    rect: [i32; 4],
}

#[derive(Serialize)]
struct Answer<'a> {
    file: String,
    form: &'a str,
    /// PDF 안의 쪽 번호 (1부터)
    page: usize,
    style: &'static str,
    width: u32,
    height: u32,
    fills: Vec<Fill>,
}

/// 글꼴별 실제 크기: 펜 글꼴은 같은 px에서 작게 보여서 키운다
fn px_for(fonts: &Fonts, kind: FontKind, px: f32) -> f32 {
    if matches!(kind, FontKind::Pen | FontKind::Brush) {
        px * fonts.pen_scale
    } else {
        px
    }
}

fn text_width(fonts: &Fonts, style: Style, px: f32, text: &str) -> f32 {
    text.chars()
        .map(|c| {
            let k = fonts.resolve(style.font, c);
            fonts.advance(k, px_for(fonts, k, px), c)
        })
        .sum()
}

/// 글을 그린다. `cy` = 글자 줄의 세로 가운데
fn draw_text(
    img: &mut RgbImage,
    fonts: &Fonts,
    style: Style,
    px: f32,
    x: f32,
    cy: f32,
    text: &str,
) {
    let (asc, desc) = fonts.metrics(FontKind::Gothic, px);
    let baseline = cy + (asc - desc) / 2.0;
    let (w, h) = (img.width() as i32, img.height() as i32);
    let mut pen_x = x;
    for c in text.chars() {
        let k = fonts.resolve(style.font, c);
        let font = fonts.get(k);
        let scale = PxScale::from(px_for(fonts, k, px));
        let glyph = font
            .glyph_id(c)
            .with_scale_and_position(scale, point(pen_x, baseline));
        pen_x += font.as_scaled(scale).h_advance(glyph.id);
        let Some(outline) = font.outline_glyph(glyph) else {
            continue;
        };
        let b = outline.px_bounds();
        outline.draw(|gx, gy, cov| {
            let (px_x, px_y) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
            if px_x < 0 || px_y < 0 || px_x >= w || px_y >= h {
                return;
            }
            let p = img.get_pixel_mut(px_x as u32, px_y as u32);
            let a = cov.clamp(0.0, 1.0);
            for (dst, src) in p.0.iter_mut().zip(style.color) {
                *dst = (f32::from(*dst) * (1.0 - a) + f32::from(src) * a).round() as u8;
            }
        });
    }
}

/// 값을 그릴 자리
struct Spot {
    x: f32,
    /// 글자 줄의 세로 가운데
    cy: f32,
    px: f32,
    /// 글의 폭
    w: f32,
    /// 표 머리글 아래 칸에 넣었으면 그 칸 (아래 줄을 이어서 채울 때 쓴다)
    cell: Option<[i32; 4]>,
}

/// 값 글자의 기준 크기
fn base_px(hit: &LabelHit) -> f32 {
    (hit.height() * 0.95).clamp(MIN_PX, MAX_PX)
}

/// 빈 칸 가운데에 글을 넣을 자리 (칸이 좁아서 글자를 더 줄여 본다)
fn fit_in_cell(
    img: &RgbImage,
    fonts: &Fonts,
    style: Style,
    hit: &LabelHit,
    c: [i32; 4],
    text: &str,
) -> Option<Spot> {
    if !blank(img, c) {
        return None;
    }
    let (cw, ch) = ((c[2] - c[0]) as f32, (c[3] - c[1]) as f32);
    SHRINK.iter().chain(&CELL_SHRINK).find_map(|s| {
        let px = base_px(hit) * s;
        let w = text_width(fonts, style, px, text);
        (w + 0.4 * hit.height() <= cw && 1.2 * px <= ch).then(|| Spot {
            x: c[0] as f32 + (cw - w) / 2.0,
            cy: c[1] as f32 + ch / 2.0,
            px,
            w,
            cell: Some(c),
        })
    })
}

/// 칸 이름만 든 칸의 오른쪽 옆 칸에 글을 넣을 자리.
///
/// 옆 칸의 같은 높이에 다른 글자가 있으면 그 칸도 이름 칸이므로 쓰지 않는다. 서명 표시("(서명 또는 인)")는 괜찮다.
fn right_cell_spot(
    img: &RgbImage,
    fonts: &Fonts,
    style: Style,
    map: &PageMap,
    hit: &LabelHit,
    text: &str,
    strict: bool,
) -> Option<Spot> {
    let r = map.right_cell(hit, strict)?;
    let h = hit.height();
    let (top, bottom) = (r[1] as f32 + 0.7 * h, r[3] as f32 - 0.7 * h);
    if top > bottom {
        return None;
    }
    let cy = hit.center_y().clamp(top, bottom);
    let mut row: Vec<_> = map
        .glyphs_in([r[0], (cy - 0.8 * h) as i32, r[2], (cy + 0.8 * h) as i32])
        .collect();
    row.sort_by(|a, b| a.rect[0].total_cmp(&b.rect[0]));
    let row_text: String = row.iter().map(|g| g.c).collect();
    // 칸 끝에 미리 찍힌 단위("원", "㎡")도 괜찮다
    let unit = UNITS.contains(&row_text.as_str());
    let sign = row_text.starts_with("(서명") || row_text.starts_with("(인");
    let short_note = row_text.starts_with('(') && row_text.ends_with(')') && row.len() <= 10;
    if !(row_text.is_empty() || unit || sign || short_note) {
        return None;
    }
    // "(주 질병·부상)" 같은 짧은 괄호 덧말이 칸 앞에 있으면 그 뒤에 적는다
    let note = row_text.starts_with('(') && row_text.ends_with(')') && row.len() <= 10 && !sign;
    let (x, limit) = match (note, row.first(), row.last()) {
        (true, _, Some(last)) => (last.rect[2] + 0.5 * h, r[2]),
        (false, Some(first), _) => (r[0] as f32 + 0.5 * h, first.rect[0] as i32),
        _ => (r[0] as f32 + 0.5 * h, r[2]),
    };
    SHRINK.iter().find_map(|s| {
        let px = base_px(hit) * s;
        let w = text_width(fonts, style, px, text);
        let half = 0.6 * px;
        let rect = [
            x as i32,
            (cy - half) as i32,
            (x + w + 0.3 * h) as i32,
            (cy + half) as i32,
        ];
        (rect[2] <= limit && blank(img, rect)).then_some(Spot {
            x,
            cy,
            px,
            w,
            cell: None,
        })
    })
}

/// 칸 이름 하나에 값을 그릴 자리: 오른쪽 옆 칸 → 오른쪽 → 같은 칸의 아래 → 가로선 아래 칸 순서로 찾는다.
///
/// 표 머리글로 보이는 이름은 아래 칸을 먼저 본다. 달마다 적는 금액 칸과 여러 줄로 나뉜 이름이 여기에 든다.
/// 여러 줄로 나뉜 이름은 아래 칸이 없으면 채우지 않는다 — 세로로 쓴 묶음 제목("연/락/처")일 수 있다.
fn find_spot(
    img: &RgbImage,
    fonts: &Fonts,
    style: Style,
    map: &PageMap,
    hit: &LabelHit,
    text: &str,
) -> Option<Spot> {
    let h = hit.height();
    let pad = 0.3 * h;
    // 이름이 여러 줄이면 이름 칸의 아래 끝에서부터 아래 칸을 찾는다
    let label_bottom = map
        .cell_of(hit.rect)
        .map(|c| c[3] - 4)
        .filter(|&y| (y as f32) > hit.rect[3] && (y as f32) < hit.rect[3] + 6.0 * h);
    let in_cell = |img: &RgbImage| {
        let cell = cell_below(img, hit).or_else(|| cell_below_from(img, hit, label_bottom?))?;
        fit_in_cell(img, fonts, style, hit, cell, text)
    };
    let table_head = hit.stacked() || hit.kind.rows() > 1;
    if table_head {
        if let Some(s) = in_cell(img) {
            return Some(s);
        }
    }
    if let Some(s) = right_cell_spot(img, fonts, style, map, hit, text, true) {
        return Some(s);
    }
    // 이름만 든 머리글 칸 아래에 선으로 둘러싸인 빈 칸이 있으면 값은 거기에 적는다
    if map.label_cell(hit.rect).is_some() {
        if let Some(s) = in_cell(img) {
            return Some(s);
        }
    }
    if hit.stacked() {
        return None;
    }
    let (x0, x1) = free_right(img, hit);
    for s in SHRINK {
        let px = base_px(hit) * s;
        let w = text_width(fonts, style, px, text);
        let half = 0.6 * px;
        // 오른쪽: 빈 구간에 들어가고, 글자 높이만큼 위아래도 비어 있어야 한다
        let cy = hit.center_y();
        let r = [
            x0,
            (cy - half) as i32,
            x0 + (w + pad) as i32,
            (cy + half) as i32,
        ];
        if r[2] + pad as i32 <= x1 && blank(img, r) {
            return Some(Spot {
                x: x0 as f32,
                cy,
                px,
                w,
                cell: None,
            });
        }
        // 아래: 이름 바로 밑 (작은 이름이 칸 위쪽에 있고 값은 그 밑에 적는 서식)
        // 이름 바로 밑부터 비어 있어야 한다 — 사이에 가로선이 있으면 다른 칸이다
        let top = hit.rect[3] + 0.2 * h;
        let r = [
            hit.rect[0] as i32,
            hit.rect[3] as i32 + 1,
            (hit.rect[0] + w + pad) as i32,
            (top + 2.0 * half) as i32,
        ];
        if blank(img, r) {
            return Some(Spot {
                x: hit.rect[0],
                cy: top + half,
                px,
                w,
                cell: None,
            });
        }
    }
    // 끝으로: 이름 칸에 다른 글자가 있어도 옆 칸이 비어 있으면 거기에, 아니면 가로선 아래 칸에 적는다
    right_cell_spot(img, fonts, style, map, hit, text, false).or_else(|| in_cell(img))
}

/// 칸 이름 왼쪽(같은 줄)에 적힌 글 (공백 없이, 왼쪽부터)
fn text_before(map: &PageMap, hit: &LabelHit) -> String {
    let mut left: Vec<_> = map
        .glyphs
        .iter()
        .filter(|g| g.rect[2] <= hit.rect[0] + 1.0)
        .filter(|g| g.center().1 > hit.rect[1] && g.center().1 < hit.rect[3])
        .collect();
    left.sort_by(|a, b| a.rect[0].total_cmp(&b.rect[0]));
    left.iter().map(|g| g.c).collect()
}

/// 그린 값 하나의 정답 기록.
///
/// 계좌번호는 "하나은행 223-634848-92624"처럼 은행 이름과 번호를 한 줄에 그리지만, 가릴 것은 번호뿐이다
/// (2026-12-03 사용자 결정). 은행 이름은 개인정보가 아닌 값으로, 번호만 `ACCOUNT`로 나눠 적는다
fn value_fills(
    fonts: &Fonts,
    style: Style,
    s: &Spot,
    label: &'static str,
    value: String,
) -> Vec<Fill> {
    let (y0, y1) = (
        (s.cy - 0.6 * s.px).floor() as i32,
        (s.cy + 0.6 * s.px).ceil() as i32,
    );
    let whole = [s.x.floor() as i32, y0, (s.x + s.w).ceil() as i32, y1];
    let split = (label == "ACCOUNT")
        .then(|| value.split_once(' '))
        .flatten()
        .filter(|(bank, number)| !bank.is_empty() && number.chars().any(|c| c.is_ascii_digit()));
    let Some((bank, number)) = split else {
        return vec![Fill {
            label,
            value,
            rect: whole,
        }];
    };
    let bank_w = text_width(fonts, style, s.px, bank);
    let number_x = s.x + text_width(fonts, style, s.px, &format!("{bank} "));
    vec![
        Fill {
            label: "NONE",
            value: bank.to_string(),
            rect: [whole[0], y0, (s.x + bank_w).ceil() as i32, y1],
        },
        Fill {
            label,
            value: number.to_string(),
            rect: [number_x.floor() as i32, y0, whole[2], y1],
        },
    ]
}

/// 쪽 하나에 값을 채운다
fn fill_page(
    img: &mut RgbImage,
    fonts: &Fonts,
    style: Style,
    map: &PageMap,
    hits: &[LabelHit],
    values: &mut Values,
    missed: &mut Vec<String>,
) -> Vec<Fill> {
    let mut fills = Vec::new();
    // 로마자 성 칸은 "이름" 칸과 짝으로만 있다. 세로로 쓴 "보/장/성"의 "성"처럼 혼자 있는 글자는 칸 이름이 아니다
    let given = hits.iter().any(|h| h.kind == Kind::GivenName);
    values.roman = given && hits.iter().any(|h| h.kind == Kind::RomanSurname);
    for hit in hits {
        if hit.kind == Kind::RomanSurname && !given {
            continue;
        }
        // 네모 글자칸이 늘어서 있으면 한 글자씩 적는다
        let boxes = marks::char_boxes(map, hit);
        if !boxes.is_empty() {
            if let Some(f) = marks::fill_char_boxes(img, fonts, style, hit, &boxes, values) {
                fills.push(f);
                continue;
            }
        }
        // 머리글이 위아래로 쌓인 표: 사람마다 정해진 줄에 적는다
        if let Some(cells) = map.stacked_rows(hit.rect) {
            for c in cells.into_iter().take(PEOPLE) {
                let value = values.make(hit.kind);
                if let Some(s) = fit_in_cell(img, fonts, style, hit, c, &value) {
                    draw_text(img, fonts, style, s.px, s.x, s.cy, &value);
                    fills.extend(value_fills(fonts, style, &s, hit.kind.label(), value));
                }
            }
            continue;
        }
        // 자리가 좁아 안 들어가면 값을 새로 뽑아 본다 (짧은 값이 나오면 들어간다)
        let mut value = String::new();
        let mut spot = None;
        let before = text_before(map, hit);
        // "[ ] 직업 (취업, 사업 …)" 처럼 체크칸 옆의 낱말은 칸 이름이 아니라 고르는 항목이다
        if before.ends_with(']') {
            continue;
        }
        let own = hit.kind == Kind::Name && (before.contains("신청인") || before.contains("신고인"));
        for t in 0..TRIES {
            // "신청인 성명"은 이 문서의 주인공 이름이다
            value = if own && t == 0 {
                values.signer()
            } else {
                values.make(hit.kind)
            };
            if value.is_empty() {
                break;
            }
            spot = find_spot(img, fonts, style, map, hit, &value);
            if spot.is_some() {
                break;
            }
        }
        if spot.is_none() && !value.is_empty() {
            missed.push(format!(
                "자리 없음: {:?} ({:.0}, {:.0})",
                hit.kind, hit.rect[0], hit.rect[1]
            ));
        }
        let mut row = 0;
        while let Some(s) = spot {
            draw_text(img, fonts, style, s.px, s.x, s.cy, &value);
            fills.extend(value_fills(fonts, style, &s, hit.kind.label(), value.clone()));
            // 표의 금액 칸은 아래 줄도 이어서 채운다 (달마다 한 줄)
            row += 1;
            let Some(cell) = s.cell.filter(|_| row < TABLE_ROWS) else {
                break;
            };
            value = values.make(hit.kind);
            spot = next_cell(img, hit, cell)
                .and_then(|c| fit_in_cell(img, fonts, style, hit, c, &value));
        }
    }
    fills.extend(marks::fill_dates(img, fonts, style, map, values));
    fills.extend(marks::fill_checks(img, style, map, values));
    fills.extend(marks::fill_numbers(img, fonts, style, map, values));
    let signs = marks::fill_signatures(img, fonts, map, values, &fills);
    fills.extend(signs);
    fills
}

/// 입력 폴더의 (양식 이름, PDF 경로) 목록
fn collect(input: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    let mut dirs: Vec<PathBuf> = fs::read_dir(input)
        .with_context(|| format!("폴더를 읽지 못했습니다: {}", input.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for d in dirs {
        let Some(form) = d.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let mut pdfs: Vec<PathBuf> = fs::read_dir(&d)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| x.eq_ignore_ascii_case("pdf"))
            })
            .collect();
        pdfs.sort();
        out.extend(pdfs.into_iter().map(|p| (form.to_string(), p)));
    }
    Ok(out)
}

pub fn run(o: &Options) -> Result<()> {
    let root = Path::new(".");
    let pdfs = collect(&o.input)?;

    if pdfs.is_empty() {
        anyhow::bail!(
            "PDF가 없습니다: {} (양식마다 하위 폴더를 만들고 그 안에 PDF를 넣습니다)",
            o.input.display()
        );
    }
    let fonts = Fonts::load(&root.join("assets/fonts"))?;
    let pdfium = mask::bind_pdfium(root)?;
    let mut values = Values::load(root)?;
    let keys = fields::keys();
    fs::create_dir_all(&o.out)?;
    let mut answers = fs::File::create(o.out.join("answers.jsonl")).context("answers.jsonl")?;
    let mut unfilled = fs::File::create(o.out.join("unfilled.txt")).context("unfilled.txt")?;
    let (mut images, mut total_fills) = (0usize, 0usize);
    for (fi, (form, pdf)) in pdfs.iter().enumerate() {
        let bytes = fs::read(pdf)?;
        let pages = match mask::read_pdf(&pdfium, &bytes, DPI) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("{form}: PDF를 읽지 못해 건너뜀 ({e})");
                continue;
            }
        };
        let hits: Vec<Vec<LabelHit>> = pages.iter().map(|p| find_labels(&p.text, &keys)).collect();
        let maps: Vec<PageMap> = pages.iter().map(|p| PageMap::new(&p.image, &p.text)).collect();
        let dir = o.out.join(form);
        fs::create_dir_all(&dir)?;
        let (mut form_images, mut form_fills) = (0usize, 0usize);
        let found: usize = hits.iter().map(Vec::len).sum();
        for copy in 0..o.copies {
            let style = STYLES[copy % STYLES.len()];
            values.reseed(o.seed ^ ((fi as u64) << 32) ^ ((copy as u64) << 16));
            let mut kept = 0;
            for (pi, page) in pages.iter().enumerate() {
                if kept >= o.max_pages {
                    break;
                }
                let mut img = page.image.clone();
                let mut missed = Vec::new();
                let fills = fill_page(
                    &mut img,
                    &fonts,
                    style,
                    &maps[pi],
                    &hits[pi],
                    &mut values,
                    &mut missed,
                );
                // 칸 이름에 값을 하나도 못 넣은 쪽은 안내문이다 (날짜·체크만 있는 쪽은 내보내지 않는다)
                if !fills.iter().any(|f| f.label != "NONE") && fills.len() < 4 {
                    continue;
                }
                if copy == 0 {
                    missed.extend(
                        maps[pi]
                            .unknown_labels(&page.image, &hits[pi])
                            .into_iter()
                            .map(|t| format!("모르는 칸 이름: {t}")),
                    );
                    for m in missed {
                        writeln!(unfilled, "{form} p{}: {m}", pi + 1)?;
                    }
                }
                kept += 1;
                let file = format!("{form}/{form}_{}_p{}.png", copy + 1, pi + 1);
                img.save(o.out.join(&file))
                    .with_context(|| format!("그림 저장 실패: {file}"))?;
                form_images += 1;
                form_fills += fills.len();
                let mut line = serde_json::to_vec(&Answer {
                    file,
                    form,
                    page: pi + 1,
                    style: style.name,
                    width: img.width(),
                    height: img.height(),
                    fills,
                })?;
                line.push(b'\n');
                answers.write_all(&line)?;
            }
        }
        eprintln!(
            "{form}: {}쪽에서 칸 이름 {found}개를 찾음 → {}부에 그림 {form_images}장, 값 {form_fills}개",
            pages.len(),
            o.copies
        );
        images += form_images;
        total_fills += form_fills;
    }
    eprintln!(
        "끝: 양식 {}종, 그림 {images}장, 값 {total_fills}개 → {}",
        pdfs.len(),
        o.out.display()
    );
    Ok(())
}
