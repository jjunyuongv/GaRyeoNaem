//! OCR 입력 전처리와 설정 (ISSUE-010). **OCR에 넣는 이미지에만** 적용한다 — 마스킹·도장 탐지는 원본 이미지를 쓴다.
//!
//! - 빨간색 약화: 붉은 픽셀(빨강이 초록·파랑보다 `RED_MARGIN` 이상 큼)을 빨강 채널 밝기의 회색으로 바꾼다.
//!   도장 인주는 밝은 회색이 되고, 인주 아래 검은 글자는 어두운 채로 남는다
//! - 세로 해상도 복원: 팩스 일반 모드(가로 200 × 세로 100dpi)를 줄 반복으로 정사각 픽셀로 만든 입력 → 짝수 줄만 남겨
//!   세로를 다시 보간 (크기 그대로라 좌표 변환 없음). 파일 dpi가 가로·세로 다르면 세로를 늘려 OCR한 뒤 좌표를 되돌린다
//! - 검출 설정: oar-ocr 기본(general)은 긴 변을 960px로 줄여 검출한다 (A4 200dpi 쪽이면 글자가 약 41% 크기로)

use image::RgbImage;
use image::imageops::{FilterType, resize};

/// 붉은 픽셀 판정 여유 (빨강 − max(초록, 파랑))
pub const RED_MARGIN: u8 = 40;

/// 줄 반복으로 볼 최소 비율 (같은 두 줄 쌍 / 전체 쌍)
pub const DOUBLED_MIN_RATIO: f64 = 0.98;

/// 세로 dpi가 가로의 이 비율 미만이면 세로를 늘린다
pub const ANISO_MAX_RATIO: f32 = 0.75;

/// OCR 설정 (전처리 + 검출)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OcrOptions {
    pub red_suppress: bool,
    pub fax_restore: bool,
    /// 검출 입력의 긴 변 상한 (oar-ocr `limit_side_len`, limit_type = max)
    pub det_limit_side: u32,
    /// DB 검출 픽셀 임계값 (`score_threshold`)
    pub det_thresh: f32,
    /// DB 검출 박스 임계값 (`box_threshold`)
    pub det_box_thresh: f32,
    /// 신뢰도가 이 값 미만인 줄만 잘라 변형([`reread_variants`])으로 다시 읽는다. 0이면 끔
    pub reread_below: f32,
    /// 재인식을 인식기만으로 (줄 4점으로 펴서 자름, 조각마다 검출하지 않음)
    pub reread_rec_only: bool,
    /// 재인식 병렬 스레드 수 (1 = 순차, 쪽 OCR과 같은 인스턴스). 2 이상이면 재인식 전용 인스턴스를 그만큼 더 올림
    pub reread_threads: usize,
}

impl OcrOptions {
    /// oar-ocr 기본값 그대로 (전처리 없음) — ISSUE-010 개선 전 기준선
    pub const BASELINE: OcrOptions = OcrOptions {
        red_suppress: false,
        fax_restore: false,
        det_limit_side: 960,
        det_thresh: 0.3,
        det_box_thresh: 0.6,
        reread_below: 0.0,
        reread_rec_only: false,
        reread_threads: 1,
    };

    /// 실행 기록용 한 줄
    pub fn describe(&self) -> String {
        format!(
            "빨강 약화 {}, 세로 복원 {}, 검출 긴 변 {} · thresh {} · box {}, 저신뢰 줄 재인식 {}",
            if self.red_suppress { "켬" } else { "끔" },
            if self.fax_restore { "켬" } else { "끔" },
            self.det_limit_side,
            self.det_thresh,
            self.det_box_thresh,
            if self.reread_below > 0.0 {
                format!(
                    "신뢰도 < {} (2배 확대·이진화{}{})",
                    self.reread_below,
                    if self.reread_rec_only {
                        ", 인식만"
                    } else {
                        ""
                    },
                    if self.reread_threads > 1 {
                        format!(", {}스레드", self.reread_threads)
                    } else {
                        String::new()
                    }
                )
            } else {
                "끔".into()
            }
        )
    }
}

impl OcrOptions {
    /// 지금 쓰는 설정 (ISSUE-010 단계별로 채택한 것)
    /// 세로 복원(`fax_restore`)은 끔: 개발용 세트에서 팩스 일반 모드 CER이 12.5% → 14.9%로 나빠짐 (보간 필터 Triangle·CatmullRom 같음)
    /// 저신뢰 줄 재인식 0.9 (2026-11-14 채택 — 유출 크게 감소, 쪽당 시간 약 4배)
    pub const CURRENT: OcrOptions = OcrOptions {
        red_suppress: true,
        reread_below: 0.9,
        ..OcrOptions::BASELINE
    };
}

impl Default for OcrOptions {
    fn default() -> Self {
        OcrOptions::CURRENT
    }
}

/// 붉은 픽셀을 빨강 채널 밝기의 회색으로
pub fn suppress_red(img: &mut RgbImage) {
    for p in img.pixels_mut() {
        let [r, g, b] = p.0;
        if r >= g.max(b).saturating_add(RED_MARGIN) {
            p.0 = [r, r, r];
        }
    }
}

/// 위아래 두 줄씩 똑같은가 (팩스 일반 모드를 줄 반복으로 되돌린 흔적)
pub fn doubled_rows(img: &RgbImage) -> bool {
    let (w, h) = img.dimensions();
    if h < 4 || h % 2 != 0 {
        return false;
    }
    let row = (w * 3) as usize;
    let pairs = img.as_raw().chunks_exact(row * 2);
    let n = pairs.len();
    let same = pairs.filter(|p| p[..row] == p[row..]).count();
    same as f64 >= DOUBLED_MIN_RATIO * n as f64
}

/// 줄 반복 입력 → 짝수 줄만 남겨 세로를 양선형으로 다시 늘린다 (크기 그대로)
pub fn restore_doubled_rows(img: &RgbImage) -> RgbImage {
    let (w, h) = img.dimensions();
    let half = RgbImage::from_fn(w, h / 2, |x, y| *img.get_pixel(x, y * 2));
    resize(&half, w, h, FilterType::Triangle)
}

/// 세로를 `factor`배로 늘린다 (가로·세로 dpi가 다른 입력)
pub fn stretch_vertical(img: &RgbImage, factor: f32) -> RgbImage {
    let (w, h) = img.dimensions();
    let nh = ((h as f32) * factor).round().max(1.0) as u32;
    resize(img, w, nh, FilterType::Triangle)
}

/// 줄 4점(왼쪽 위·오른쪽 위·오른쪽 아래·왼쪽 아래)을 직사각형으로 펴서 자른다 (기울기·원근 보정, 양선형 표본).
/// 크기 = 윗변·아랫변 중 긴 쪽 × 왼변·오른변 중 긴 쪽. 너무 작으면 None
pub fn quad_crop(img: &RgbImage, q: &[[f32; 2]; 4]) -> Option<RgbImage> {
    let len = |a: [f32; 2], b: [f32; 2]| (b[0] - a[0]).hypot(b[1] - a[1]);
    let w = len(q[0], q[1]).max(len(q[3], q[2])).round();
    let h = len(q[0], q[3]).max(len(q[1], q[2])).round();
    if w < 4.0 || h < 4.0 || w > 8000.0 || h > 2000.0 {
        return None;
    }
    let (iw, ih) = img.dimensions();
    let sample = |x: f32, y: f32| -> [u8; 3] {
        let x = x.clamp(0.0, iw as f32 - 1.0);
        let y = y.clamp(0.0, ih as f32 - 1.0);
        let (x0, y0) = (x.floor() as u32, y.floor() as u32);
        let (x1, y1) = ((x0 + 1).min(iw - 1), (y0 + 1).min(ih - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let p = |a: u32, b: u32| img.get_pixel(a, b).0;
        let mut out = [0u8; 3];
        for (c, o) in out.iter_mut().enumerate() {
            let top = f32::from(p(x0, y0)[c]) * (1.0 - fx) + f32::from(p(x1, y0)[c]) * fx;
            let bot = f32::from(p(x0, y1)[c]) * (1.0 - fx) + f32::from(p(x1, y1)[c]) * fx;
            *o = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
        }
        out
    };
    Some(RgbImage::from_fn(w as u32, h as u32, |x, y| {
        let u = (x as f32 + 0.5) / w;
        let v = (y as f32 + 0.5) / h;
        let top = [
            q[0][0] + (q[1][0] - q[0][0]) * u,
            q[0][1] + (q[1][1] - q[0][1]) * u,
        ];
        let bot = [
            q[3][0] + (q[2][0] - q[3][0]) * u,
            q[3][1] + (q[2][1] - q[3][1]) * u,
        ];
        image::Rgb(sample(
            top[0] + (bot[0] - top[0]) * v,
            top[1] + (bot[1] - top[1]) * v,
        ))
    }))
}

/// 재인식 변형 수 ([`reread_variants`]가 만드는 이미지 수)
pub const REREAD_VARIANTS: usize = 2;

/// 재인식 변형 이름 (채택 수 집계용, [`reread_variants`] 순서)
pub const REREAD_VARIANT_NAMES: [&str; REREAD_VARIANTS] = ["2배 확대", "2배 + 이진화"];

/// 저신뢰 줄 재인식 변형 (줄 조각 → 2배 확대 / 2배 + Otsu 이진화).
/// 2026-11-14: "2배 + 대비 늘림"은 뺌 — 세 변형 채택 수 확대 372·대비 184·이진화 179 (개발용 두 세트)에서
/// 단순 확대와 가장 비슷한 변형이라 시간만 늘림 (ISSUE-010 시도 기록)
pub fn reread_variants(crop: &RgbImage) -> Vec<RgbImage> {
    let (w, h) = crop.dimensions();
    let up = resize(crop, w * 2, h * 2, FilterType::CatmullRom);
    let t = otsu(&up);
    let bin = RgbImage::from_fn(w * 2, h * 2, |x, y| {
        let v = if luma(up.get_pixel(x, y).0) < t {
            0
        } else {
            255
        };
        image::Rgb([v; 3])
    });
    vec![up, bin]
}

fn luma(p: [u8; 3]) -> u8 {
    ((u32::from(p[0]) * 299 + u32::from(p[1]) * 587 + u32::from(p[2]) * 114) / 1000) as u8
}

/// Otsu 문턱값 (밝기 히스토그램)
fn otsu(img: &RgbImage) -> u8 {
    let mut hist = [0u64; 256];
    for p in img.pixels() {
        hist[luma(p.0) as usize] += 1;
    }
    let total: u64 = hist.iter().sum();
    let sum: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, n)| i as f64 * *n as f64)
        .sum();
    let (mut wb, mut sb, mut best, mut t) = (0u64, 0f64, -1f64, 128u8);
    for (i, n) in hist.iter().enumerate() {
        wb += n;
        if wb == 0 || wb == total {
            continue;
        }
        sb += i as f64 * *n as f64;
        let wf = total - wb;
        let (mb, mf) = (sb / wb as f64, (sum - sb) / wf as f64);
        let between = wb as f64 * wf as f64 * (mb - mf).powi(2);
        if between > best {
            best = between;
            t = i as u8;
        }
    }
    t.saturating_add(1)
}

/// 파일 머리의 dpi (가로, 세로): PNG pHYs(미터당 픽셀), JPEG JFIF(dpi·dpcm). 없으면 None
pub fn file_dpi(b: &[u8]) -> Option<(f32, f32)> {
    if b.starts_with(b"\x89PNG") {
        let i = b.windows(4).position(|w| w == b"pHYs")?;
        let rd = |o: usize| -> Option<u32> {
            Some(u32::from_be_bytes([
                *b.get(o)?,
                *b.get(o + 1)?,
                *b.get(o + 2)?,
                *b.get(o + 3)?,
            ]))
        };
        let (x, y, unit) = (rd(i + 4)?, rd(i + 8)?, *b.get(i + 12)?);
        return (unit == 1 && x > 0 && y > 0).then_some((x as f32 * 0.0254, y as f32 * 0.0254));
    }
    if b.starts_with(&[0xFF, 0xD8]) {
        let i = b.windows(5).position(|w| w == b"JFIF\0")?;
        let unit = *b.get(i + 7)?;
        let x = u16::from_be_bytes([*b.get(i + 8)?, *b.get(i + 9)?]);
        let y = u16::from_be_bytes([*b.get(i + 10)?, *b.get(i + 11)?]);
        let k = match unit {
            1 => 1.0,
            2 => 2.54,
            _ => return None,
        };
        return (x > 0 && y > 0).then_some((f32::from(x) * k, f32::from(y) * k));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn red_pixels_become_gray_others_stay() {
        let mut img = RgbImage::from_vec(3, 1, vec![200, 40, 50, 20, 20, 20, 230, 200, 185])
            .unwrap_or_default();
        suppress_red(&mut img);
        assert_eq!(img.get_pixel(0, 0), &Rgb([200, 200, 200])); // 도장 인주
        assert_eq!(img.get_pixel(1, 0), &Rgb([20, 20, 20])); // 검은 글자
        assert_eq!(img.get_pixel(2, 0), &Rgb([230, 200, 185])); // 누런 종이 (여유 안)
    }

    #[test]
    fn doubled_rows_are_detected_and_restored_in_place() {
        let half = RgbImage::from_fn(4, 4, |_, y| Rgb([if y % 2 == 0 { 0 } else { 255 }; 3]));
        let doubled = RgbImage::from_fn(4, 8, |x, y| *half.get_pixel(x, y / 2));
        assert!(doubled_rows(&doubled));
        assert!(!doubled_rows(&half));
        let r = restore_doubled_rows(&doubled);
        assert_eq!(r.dimensions(), (4, 8));
        // 보간으로 검은 줄과 흰 줄 사이에 중간 밝기가 생김
        assert!(r.pixels().any(|p| p.0[0] > 0 && p.0[0] < 255));
    }

    #[test]
    fn reread_variants_are_doubled_and_binarized() {
        let crop = RgbImage::from_fn(10, 4, |x, _| Rgb([if x < 5 { 30 } else { 220 }; 3]));
        let v = reread_variants(&crop);
        assert_eq!(v.len(), REREAD_VARIANTS);
        assert!(v.iter().all(|i| i.dimensions() == (20, 8)));
        // 이진화: 0 또는 255만
        assert!(v[1].pixels().all(|p| p.0[0] == 0 || p.0[0] == 255));
    }

    #[test]
    fn quad_crop_straightens_and_sizes_by_edges() {
        let img = RgbImage::from_fn(50, 50, |x, _| Rgb([if x < 25 { 0 } else { 255 }; 3]));
        let q = [[10.0, 10.0], [40.0, 10.0], [40.0, 20.0], [10.0, 20.0]];
        let c = quad_crop(&img, &q).unwrap_or_default();
        assert_eq!(c.dimensions(), (30, 10));
        assert!(c.get_pixel(0, 5).0[0] < 10 && c.get_pixel(29, 5).0[0] > 245);
        assert!(quad_crop(&img, &[[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]]).is_none());
    }

    #[test]
    fn reads_png_phys_and_jfif_density() {
        // PNG: 시그니처 + pHYs 청크 (204 × 98 dpi ≈ 8031 × 3858 px/m)
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x09pHYs".to_vec();
        png.extend(8031u32.to_be_bytes());
        png.extend(3858u32.to_be_bytes());
        png.push(1);
        let (x, y) = file_dpi(&png).unwrap_or_default();
        assert!((x - 204.0).abs() < 0.5 && (y - 98.0).abs() < 0.5, "{x} {y}");
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 16];
        jpg.extend(b"JFIF\0\x01\x01\x01");
        jpg.extend(200u16.to_be_bytes());
        jpg.extend(100u16.to_be_bytes());
        assert_eq!(file_dpi(&jpg), Some((200.0, 100.0)));
        assert_eq!(file_dpi(b"nothing"), None);
        let s = stretch_vertical(&RgbImage::new(10, 50), 2.0);
        assert_eq!(s.dimensions(), (10, 100));
    }
}
