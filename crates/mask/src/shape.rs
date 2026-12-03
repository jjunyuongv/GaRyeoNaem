//! 마스크 모양 정리 (ISSUE-003·010, 리포트 10절 ①): 손글씨 값 칸·박스 높이 들쭉날쭉 정리
//!
//! - **표 칸**: 값 사각형 중심에서 위·아래로 가로 직선(쪽 기울기를 따라 85% 이상 어두운 행)을 찾고, 그 사이 높이
//!   전체에 걸친 세로 직선을 좌·우로 찾는다. 네 변이 다 있고 칸 높이가 표준 줄 높이 × `cell_max_h` 이하면
//!   칸 안쪽(선에서 `CELL_INSET`px 안)을 채운다. 세로선은 칸 높이 전체로 확인하므로 글자 획을 선으로 보지 않는다
//! - **표가 아니면**: 높이를 쪽 표준 줄 높이 H(OCR 줄 왼변 길이의 중앙값) × `line_h`로 맞추고, 원래 높이가
//!   H × `big_ratio`를 넘는 값(손글씨처럼 큰 글씨)은 H × `big_h`로. 좌우 여백 H × `pad_h`.
//!   위아래는 가로로 겹치는 이웃 OCR 줄(줄 중심으로 위·아래 판정)에서 멈춘다
//! - 같은 줄(중심 높이 차 ≤ H/2)에서 간격 H × `gap_h` 이하인 사각형은 하나로 합친다
//! - **안전 조건**: 결과 사각형은 항상 원래 사각형을 포함한다 (이웃 줄에서 멈출 때도 원래 영역 안쪽으로는 자르지 않음)

use image::RgbImage;
use ocr::OcrPage;

/// 마스크 모양 정리 설정 (팩 `[mask]`, 값은 쪽 표준 줄 높이 H 배수)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapeOptions {
    pub table_cells: bool,
    pub cell_max_h: f32,
    pub line_h: f32,
    pub big_ratio: f32,
    pub big_h: f32,
    pub pad_h: f32,
    pub gap_h: f32,
}

/// 칸 안쪽으로 들이는 픽셀 (선 두께)
pub const CELL_INSET: f32 = 3.0;

fn luma(p: [u8; 3]) -> u32 {
    (u32::from(p[0]) * 299 + u32::from(p[1]) * 587 + u32::from(p[2]) * 114) / 1000
}

/// 쪽 기울기 (긴 줄 윗변 기울기 중앙값)와 표준 줄 높이 (줄 왼변 길이 중앙값)
pub fn page_geometry(page: &OcrPage) -> (f32, f32) {
    let mut slopes: Vec<f32> = page
        .lines
        .iter()
        .filter_map(|l| {
            let dx = l.poly[1][0] - l.poly[0][0];
            (dx > 80.0).then(|| (l.poly[1][1] - l.poly[0][1]) / dx)
        })
        .collect();
    slopes.sort_by(f32::total_cmp);
    let mut hs: Vec<f32> = page
        .lines
        .iter()
        .map(|l| (l.poly[3][0] - l.poly[0][0]).hypot(l.poly[3][1] - l.poly[0][1]))
        .filter(|h| *h > 2.0)
        .collect();
    hs.sort_by(f32::total_cmp);
    (
        slopes.get(slopes.len() / 2).copied().unwrap_or(0.0),
        hs.get(hs.len() / 2).copied().unwrap_or(30.0),
    )
}

/// 어두운 픽셀 판정 (선 찾기용)
struct Dark<'a> {
    img: &'a RgbImage,
}

impl Dark<'_> {
    fn at(&self, x: f32, y: f32) -> bool {
        let (w, h) = self.img.dimensions();
        if x < 0.0 || y < 0.0 || x >= w as f32 || y >= h as f32 {
            return false;
        }
        luma(self.img.get_pixel(x as u32, y as u32).0) < 120
    }

    /// y줄(쪽 기울기 s, 기준 x = xc)이 x 범위에서 85% 이상 어두운가 (위아래 1px 허용)
    fn h_line(&self, y: f32, x0: f32, x1: f32, s: f32, xc: f32) -> bool {
        let n = (x1 - x0).max(1.0) as usize;
        let mut dark = 0;
        for i in 0..n {
            let x = x0 + i as f32;
            let yy = y + s * (x - xc);
            if self.at(x, yy) || self.at(x, yy - 1.0) || self.at(x, yy + 1.0) {
                dark += 1;
            }
        }
        dark as f32 >= 0.85 * n as f32
    }

    /// x열(기울기에 수직)이 y 범위에서 85% 이상 어두운가 (좌우 1px 허용)
    fn v_line(&self, x: f32, y0: f32, y1: f32, s: f32, yc: f32) -> bool {
        let n = (y1 - y0).max(1.0) as usize;
        let mut dark = 0;
        for i in 0..n {
            let y = y0 + i as f32;
            let xx = x - s * (y - yc);
            if self.at(xx, y) || self.at(xx - 1.0, y) || self.at(xx + 1.0, y) {
                dark += 1;
            }
        }
        dark as f32 >= 0.85 * n as f32
    }
}

/// 사각형을 둘러싼 표 칸 안쪽 (없으면 None)
fn find_cell(d: &Dark, r: [f32; 4], s: f32, hh: f32, o: &ShapeOptions) -> Option<[f32; 4]> {
    let (w, _) = d.img.dimensions();
    let cx = (r[0] + r[2]) / 2.0;
    let cy = (r[1] + r[3]) / 2.0;
    let (x0, x1) = (r[0].max(0.0), r[2].max(r[0] + 40.0));
    let reach = hh * o.cell_max_h;
    let top = (0..reach as usize)
        .map(|i| cy - i as f32)
        .find(|y| *y < r[1] && d.h_line(*y, x0, x1, s, cx))?;
    let bot = (0..reach as usize)
        .map(|i| cy + i as f32)
        .find(|y| *y > r[3] && d.h_line(*y, x0, x1, s, cx))?;
    if bot - top > reach {
        return None;
    }
    let (iy0, iy1) = (top + CELL_INSET, bot - CELL_INSET);
    if iy1 - iy0 < 4.0 {
        return None;
    }
    let max_x = w as f32 * 0.6;
    let left = (0..max_x as usize)
        .map(|i| r[0] - i as f32)
        .take_while(|x| *x >= 0.0)
        .find(|x| d.v_line(*x, iy0, iy1, s, cy))?;
    let right = (0..max_x as usize)
        .map(|i| r[2] + i as f32)
        .take_while(|x| *x < w as f32)
        .find(|x| d.v_line(*x, iy0, iy1, s, cy))?;
    Some([left + CELL_INSET, iy0, right - CELL_INSET, iy1])
}

fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// 사각형 정리 → (원래 사각형 번호, 정리한 사각형). 합친 사각형은 앞 번호. 결과는 원래 사각형을 모두 포함한다
pub fn normalize_rects(
    img: &RgbImage,
    page: &OcrPage,
    rects: &[[f32; 4]],
    o: &ShapeOptions,
) -> Vec<(usize, [f32; 4])> {
    let (s, hh) = page_geometry(page);
    let d = Dark { img };
    let lines: Vec<[f32; 4]> = page
        .lines
        .iter()
        .map(|l| {
            let xs = l.poly.iter().map(|p| p[0]);
            let ys = l.poly.iter().map(|p| p[1]);
            [
                xs.clone().fold(f32::MAX, f32::min),
                ys.clone().fold(f32::MAX, f32::min),
                xs.fold(f32::MIN, f32::max),
                ys.fold(f32::MIN, f32::max),
            ]
        })
        .collect();
    let mut items: Vec<(usize, [f32; 4], bool)> = Vec::new(); // (번호, 사각형, 표 칸)
    for (i, r) in rects.iter().enumerate() {
        if o.table_cells
            && let Some(c) = find_cell(&d, *r, s, hh, o)
        {
            items.push((i, union(c, *r), true));
            continue;
        }
        let cy = (r[1] + r[3]) / 2.0;
        let h = if r[3] - r[1] > hh * o.big_ratio {
            hh * o.big_h
        } else {
            hh * o.line_h
        };
        let mut n = [
            r[0] - hh * o.pad_h,
            cy - h / 2.0,
            r[2] + hh * o.pad_h,
            cy + h / 2.0,
        ];
        // 이웃 줄에서 멈춤 (원래 영역 안쪽으로는 자르지 않음)
        for q in &lines {
            if q[2] <= n[0] || q[0] >= n[2] || q[3] - q[1] > 3.0 * hh {
                continue;
            }
            let qc = (q[1] + q[3]) / 2.0;
            if qc > cy + 0.5 * hh {
                n[3] = n[3].min(q[1]);
            } else if qc < cy - 0.5 * hh {
                n[1] = n[1].max(q[3]);
            }
        }
        items.push((i, union(n, *r), false));
    }
    // 같은 줄 가까운 사각형 합치기 (표 칸끼리·칸과 줄은 합치지 않음 — 칸 경계를 넘지 않게)
    items.sort_by(|a, b| {
        let ca = (a.1[1] + a.1[3]) / 2.0;
        let cb = (b.1[1] + b.1[3]) / 2.0;
        (ca / hh)
            .round()
            .total_cmp(&(cb / hh).round())
            .then(a.1[0].total_cmp(&b.1[0]))
    });
    let mut out: Vec<(usize, [f32; 4], bool)> = Vec::new();
    for it in items {
        if let Some(last) = out.last_mut()
            && !last.2
            && !it.2
            && ((last.1[1] + last.1[3]) / 2.0 - (it.1[1] + it.1[3]) / 2.0).abs() <= 0.5 * hh
            && it.1[0] - last.1[2] <= o.gap_h * hh
        {
            last.1 = union(last.1, it.1);
            last.0 = last.0.min(it.0);
            continue;
        }
        out.push(it);
    }
    out.into_iter().map(|(i, r, _)| (i, r)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;
    use ocr::OcrLine;

    fn line(x: f32, y: f32, w: f32, h: f32) -> OcrLine {
        OcrLine {
            text: "가".into(),
            confidence: 1.0,
            poly: [[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
            char_boxes: vec![[x, y, x + w, y + h]],
        }
    }

    fn opts() -> ShapeOptions {
        ShapeOptions {
            table_cells: true,
            cell_max_h: 3.0,
            line_h: 1.0,
            big_ratio: 1.4,
            big_h: 1.6,
            pad_h: 0.2,
            gap_h: 0.5,
        }
    }

    fn contains(a: [f32; 4], b: [f32; 4]) -> bool {
        a[0] <= b[0] + 1e-3 && a[1] <= b[1] + 1e-3 && a[2] >= b[2] - 1e-3 && a[3] >= b[3] - 1e-3
    }

    #[test]
    fn fills_table_cell_inside_borders() {
        // 흰 쪽에 칸 하나 (x 100~400, y 100~160, 선 두께 2)
        let mut img = RgbImage::from_pixel(600, 400, Rgb([255, 255, 255]));
        for x in 100..=400 {
            for t in 0..2 {
                img.put_pixel(x, 100 + t, Rgb([0, 0, 0]));
                img.put_pixel(x, 159 + t, Rgb([0, 0, 0]));
            }
        }
        for y in 100..=160 {
            for t in 0..2 {
                img.put_pixel(100 + t, y, Rgb([0, 0, 0]));
                img.put_pixel(399 + t, y, Rgb([0, 0, 0]));
            }
        }
        let page = OcrPage {
            width: 600,
            height: 400,
            replaced: Vec::new(),
            lines: vec![line(150.0, 120.0, 100.0, 20.0)],
        };
        let r = normalize_rects(&img, &page, &[[150.0, 118.0, 250.0, 142.0]], &opts());
        assert_eq!(r.len(), 1);
        let c = r[0].1;
        // 칸 안쪽: 선에서 3px 안
        assert!(
            c[0] > 100.0 && c[0] < 108.0 && c[2] > 392.0 && c[2] < 400.0,
            "{c:?}"
        );
        assert!(
            c[1] > 100.0 && c[1] < 108.0 && c[3] > 152.0 && c[3] < 160.0,
            "{c:?}"
        );
    }

    #[test]
    fn normalizes_height_merges_same_line_and_stops_at_neighbors() {
        let img = RgbImage::from_pixel(800, 400, Rgb([255, 255, 255]));
        // 표준 줄 높이 20 (줄 세 개), 아랫줄 y 125~145
        let page = OcrPage {
            width: 800,
            height: 400,
            replaced: Vec::new(),
            lines: vec![
                line(100.0, 100.0, 300.0, 20.0),
                line(100.0, 125.0, 300.0, 20.0),
                line(100.0, 60.0, 300.0, 20.0),
            ],
        };
        // 같은 줄 두 조각(높이 다름, 간격 8px) + 손글씨처럼 큰 값(높이 40)
        let rects = [
            [150.0, 104.0, 200.0, 116.0],
            [208.0, 102.0, 260.0, 118.0],
            [500.0, 200.0, 560.0, 240.0],
        ];
        let r = normalize_rects(&img, &page, &rects, &opts());
        assert_eq!(r.len(), 2, "{r:?}");
        let a = r.iter().find(|x| x.0 == 0).map(|x| x.1).unwrap_or_default();
        // 합친 줄: x 146~264, 높이 20(중심 110 → 100~120, 아랫줄 위쪽 125에서 멈출 필요 없음)
        assert!(
            (a[0] - 146.0).abs() < 1e-3 && (a[2] - 264.0).abs() < 1e-3,
            "{a:?}"
        );
        assert!(
            (a[1] - 100.0).abs() < 1.0 && (a[3] - 120.0).abs() < 1.0,
            "{a:?}"
        );
        // 큰 값: 높이 max(1.6 × 20, 원래 40) = 원래를 포함
        let b = r.iter().find(|x| x.0 == 2).map(|x| x.1).unwrap_or_default();
        assert!(contains(b, rects[2]), "{b:?}");
    }

    #[test]
    fn result_always_contains_original_rects() {
        // 무작위 사각형·줄 (고정 시드 LCG) — 결과가 원래 사각형을 모두 포함하는지
        let mut seed: u64 = 42;
        let mut next = |m: f32| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((seed >> 33) as f32 / (1u64 << 31) as f32) * m
        };
        let mut img = RgbImage::from_pixel(800, 800, Rgb([255, 255, 255]));
        // 표 선 몇 개
        for x in 50..750 {
            img.put_pixel(x, 300, Rgb([0, 0, 0]));
            img.put_pixel(x, 360, Rgb([0, 0, 0]));
        }
        for y in 300..=360 {
            img.put_pixel(50, y, Rgb([0, 0, 0]));
            img.put_pixel(749, y, Rgb([0, 0, 0]));
        }
        for _ in 0..30 {
            let lines: Vec<OcrLine> = (0..8)
                .map(|_| {
                    line(
                        next(600.0),
                        next(700.0),
                        50.0 + next(200.0),
                        15.0 + next(15.0),
                    )
                })
                .collect();
            let page = OcrPage {
                width: 800,
                height: 800,
                replaced: Vec::new(),
                lines,
            };
            let rects: Vec<[f32; 4]> = (0..10)
                .map(|_| {
                    let (x, y) = (next(700.0), next(750.0));
                    [x, y, x + 5.0 + next(150.0), y + 5.0 + next(50.0)]
                })
                .collect();
            let out = normalize_rects(&img, &page, &rects, &opts());
            for r in &rects {
                assert!(
                    out.iter().any(|(_, o)| contains(*o, *r)),
                    "{r:?} 포함 안 됨"
                );
            }
        }
    }
}
