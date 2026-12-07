//! `oar-ocr` 래퍼 (PLAN.md 7·8단계): PP-OCRv5 server 검출 + 한국어 인식 → 줄 텍스트 + 줄 박스 + 글자 박스
//!
//! 모델 파일 (기본 `models/ocr/monkt/`, `monkt/paddleocr-onnx`): `det.onnx`(server_det), `rec.onnx`(한국어), `dict.txt`.
//! 오류 메시지에는 인식한 글자를 넣지 않는다 (개인정보 원문이 로그에 남지 않게).
//! OCR 입력 전처리·검출 설정은 [`prep::OcrOptions`] (OCR에 넣는 이미지에만 — 마스킹은 원본).

pub mod prep;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::Instant;

use image::RgbImage;
use oar_ocr::core::config::OrtSessionConfig;
use oar_ocr::core::{AdapterBuilder, ImageTaskInput, ModelAdapter};
use oar_ocr::domain::TextRegion;
use oar_ocr::domain::adapters::{
    TextDetectionAdapter, TextDetectionAdapterBuilder, TextRecognitionAdapter,
    TextRecognitionAdapterBuilder,
};
use oar_ocr::domain::tasks::text_detection::TextDetectionConfig;
use oar_ocr::oarocr::{OAROCR, OAROCRBuilder};
use oar_ocr::processors::LimitType;
pub use prep::OcrOptions;

#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    #[error("OCR 모델 파일이 없습니다: {0}")]
    MissingModel(String),
    #[error("OCR 엔진 준비 실패: {0}")]
    Build(String),
    #[error("OCR 실행 실패: {0}")]
    Predict(String),
}

/// OCR이 쓰는 ONNX Runtime 환경. `ort`는 프로세스에 환경을 하나만 만들 수 있어서,
/// 같은 프로세스에서 다른 모델을 `ort`로 돌릴 때는 이 환경으로 세션을 만든다.
pub fn ort_environment() -> Result<ort::environment::Environment, OcrError> {
    oar_ocr::core::inference::initialize_ort_environment()
        .map_err(|e| OcrError::Build(e.to_string()))
}

/// 모델 파일 경로
#[derive(Debug, Clone)]
pub struct OcrModels {
    pub det: PathBuf,
    pub rec: PathBuf,
    pub dict: PathBuf,
}

impl OcrModels {
    /// `dir/det.onnx`, `dir/rec.onnx`, `dir/dict.txt`
    pub fn in_dir(dir: &Path) -> Self {
        OcrModels {
            det: dir.join("det.onnx"),
            rec: dir.join("rec.onnx"),
            dict: dir.join("dict.txt"),
        }
    }
}

/// 인식한 줄 하나
#[derive(Debug, Clone)]
pub struct OcrLine {
    pub text: String,
    pub confidence: f32,
    /// 줄 박스 4점 (이미지 픽셀)
    pub poly: [[f32; 2]; 4],
    /// 글자마다 박스 [x0, y0, x1, y1] (`text`의 글자 순서, 없으면 줄 박스를 글자 수로 나눔)
    pub char_boxes: Vec<[f32; 4]>,
}

/// 쪽 하나의 OCR 결과
#[derive(Debug, Clone, Default)]
pub struct OcrPage {
    pub width: u32,
    pub height: u32,
    pub lines: Vec<OcrLine>,
    /// 저신뢰 줄 재인식으로 바뀌기 전의 원래 줄 (`lines`에는 없음). 서명란 앵커는 양쪽에서 찾는다 (ISSUE-010)
    pub replaced: Vec<OcrLine>,
}

pub struct OcrEngine {
    inner: OAROCR,
    opts: OcrOptions,
    det_cfg: TextDetectionConfig,
    /// 검출 시간 측정용 검출기 (같은 모델·설정, [`OcrEngine::enable_det_probe`]로 켬)
    det_probe: Option<TextDetectionAdapter>,
    /// 재인식 "인식만" 경로의 인식기 (`reread_rec_only`일 때만)
    rec_only: Option<TextRecognitionAdapter>,
    /// 재인식 병렬 전용 인스턴스 (`reread_threads` ≥ 2일 때, 각 intra-op 스레드 = 코어 수 / 스레드 수)
    reread_workers: Vec<OAROCR>,
    /// 저신뢰 줄 재인식 누계 (시도한 줄, 바꾼 줄)
    reread: Cell<(usize, usize)>,
    /// 재인식에서 채택된 변형별 횟수 ([`prep::reread_variants`] 순서)
    reread_wins: Cell<[usize; prep::REREAD_VARIANTS]>,
    /// 마지막 인식의 단계별 시간
    last: Cell<OcrTimes>,
}

/// 인식 한 번의 단계별 시간(초)
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OcrTimes {
    /// OCR 입력 전처리 (빨간색 약화·세로 복원)
    pub prep: f64,
    /// 검출+인식 (oar-ocr 한 번)
    pub ocr: f64,
    /// 검출만 다시 돌린 시간 (측정용 — 처리 시간에는 넣지 않음, 없으면 0)
    pub det_probe: f64,
    /// 저신뢰 줄 재인식
    pub reread: f64,
}

/// oar-ocr 영역 하나 → 줄 (글자 박스가 없거나 수가 다르면 줄 박스를 글자 수로 나눔)
fn region_line(r: &TextRegion) -> Option<OcrLine> {
    let text = r.text.as_ref().map(|t| t.to_string())?;
    if text.trim().is_empty() {
        return None;
    }
    let pts = &r.bounding_box.points;
    let rect = rect_of(pts);
    let poly = if pts.len() == 4 {
        [
            [pts[0].x, pts[0].y],
            [pts[1].x, pts[1].y],
            [pts[2].x, pts[2].y],
            [pts[3].x, pts[3].y],
        ]
    } else {
        [
            [rect[0], rect[1]],
            [rect[2], rect[1]],
            [rect[2], rect[3]],
            [rect[0], rect[3]],
        ]
    };
    let n = text.chars().count();
    let char_boxes: Vec<[f32; 4]> = match &r.word_boxes {
        Some(wb) if wb.len() == n => wb.iter().map(|b| rect_of(&b.points)).collect(),
        _ => {
            let w = (rect[2] - rect[0]) / n.max(1) as f32;
            (0..n)
                .map(|i| {
                    [
                        rect[0] + w * i as f32,
                        rect[1],
                        rect[0] + w * (i + 1) as f32,
                        rect[3],
                    ]
                })
                .collect()
        }
    };
    let char_boxes = char_boxes
        .into_iter()
        .map(|b| fit_box_to_poly(&poly, b))
        .collect();
    Some(OcrLine {
        text,
        confidence: r.confidence.unwrap_or(0.0),
        poly,
        char_boxes,
    })
}

/// 조각 좌표(확대 `k`배) → 쪽 좌표 (`dx`, `dy` = 조각 왼쪽 위)
fn map_line(mut l: OcrLine, k: f32, dx: f32, dy: f32) -> OcrLine {
    for p in &mut l.poly {
        p[0] = p[0] / k + dx;
        p[1] = p[1] / k + dy;
    }
    for b in &mut l.char_boxes {
        *b = [b[0] / k + dx, b[1] / k + dy, b[2] / k + dx, b[3] / k + dy];
    }
    l
}

/// 인식 결과 → 줄 4점 위의 줄: 글자 경계 = 이웃 글자 중심의 중간점 (양 끝은 바깥으로 반 칸).
/// 위치가 글자 수와 다르면 줄을 글자 수로 나눈다
fn line_on_quad(poly: &[[f32; 2]; 4], text: String, confidence: f32, pos: &[f32]) -> OcrLine {
    let n = text.chars().count();
    let bounds: Vec<f32> = if pos.len() == n && n >= 2 {
        let mut b = vec![(pos[0] - (pos[1] - pos[0]) / 2.0).max(0.0)];
        b.extend(pos.windows(2).map(|w| (w[0] + w[1]) / 2.0));
        b.push((pos[n - 1] + (pos[n - 1] - pos[n - 2]) / 2.0).min(1.0));
        b
    } else {
        (0..=n).map(|i| i as f32 / n.max(1) as f32).collect()
    };
    let at =
        |a: [f32; 2], b: [f32; 2], u: f32| [a[0] + (b[0] - a[0]) * u, a[1] + (b[1] - a[1]) * u];
    let char_boxes = bounds
        .windows(2)
        .map(|w| {
            let pts = [
                at(poly[0], poly[1], w[0]),
                at(poly[0], poly[1], w[1]),
                at(poly[3], poly[2], w[1]),
                at(poly[3], poly[2], w[0]),
            ];
            fit_box_to_poly(poly, rect_of_poly(&pts))
        })
        .collect();
    OcrLine {
        text,
        confidence,
        poly: *poly,
        char_boxes,
    }
}

fn core_len(s: &str) -> usize {
    s.chars().filter(|c| !c.is_whitespace()).count()
}

fn rect_of(points: &[oar_ocr::processors::Point]) -> [f32; 4] {
    let xs = points.iter().map(|p| p.x);
    let ys = points.iter().map(|p| p.y);
    [
        xs.clone().fold(f32::MAX, f32::min),
        ys.clone().fold(f32::MAX, f32::min),
        xs.fold(f32::MIN, f32::max),
        ys.fold(f32::MIN, f32::max),
    ]
}

/// 기울어진 줄에서 글자 박스의 세로 범위를 줄 4점의 위·아래 변에 맞춘다.
/// oar-ocr 글자 박스는 줄의 축 정렬 박스 높이를 그대로 써서, 기울어진 줄이면 위아래 줄까지 걸친다 (ISSUE-005).
/// 줄 안쪽으로만 줄인다 (원래 범위를 넘지 않음).
pub fn fit_box_to_poly(poly: &[[f32; 2]; 4], b: [f32; 4]) -> [f32; 4] {
    // 위 변·아래 변: 평균 y가 작은 쪽이 위
    let e1 = (poly[0], poly[1]);
    let e2 = (poly[3], poly[2]);
    let (top, bottom) = if e1.0[1] + e1.1[1] <= e2.0[1] + e2.1[1] {
        (e1, e2)
    } else {
        (e2, e1)
    };
    let at = |e: ([f32; 2], [f32; 2]), x: f32| -> Option<f32> {
        let dx = e.1[0] - e.0[0];
        if dx.abs() < 1.0 {
            return None;
        }
        let t = ((x - e.0[0]) / dx).clamp(0.0, 1.0);
        Some(e.0[1] + t * (e.1[1] - e.0[1]))
    };
    let (Some(t0), Some(t1), Some(b0), Some(b1)) = (
        at(top, b[0]),
        at(top, b[2]),
        at(bottom, b[0]),
        at(bottom, b[2]),
    ) else {
        return b;
    };
    let y0 = t0.min(t1).max(b[1]);
    let y1 = b0.max(b1).min(b[3]);
    if y1 - y0 < 2.0 {
        return b;
    }
    [b[0], y0, b[2], y1]
}

/// 같은 줄의 연속된 글자 박스들을 사각형으로 묶는다. 묶음 높이가 글자 박스 높이의 1.25배를 넘으면
/// (기울어진 줄) 새 묶음을 시작해, 긴 값도 기울기를 따라 여러 사각형으로 덮는다
pub fn segment_rects(boxes: impl IntoIterator<Item = [f32; 4]>) -> Vec<[f32; 4]> {
    let mut out = Vec::new();
    let mut cur: Option<([f32; 4], f32)> = None; // (묶음, 묶음 안 가장 큰 글자 높이)
    for b in boxes {
        let bh = b[3] - b[1];
        cur = match cur {
            Some((r, mh)) => {
                let u = [
                    r[0].min(b[0]),
                    r[1].min(b[1]),
                    r[2].max(b[2]),
                    r[3].max(b[3]),
                ];
                let mh2 = mh.max(bh);
                if u[3] - u[1] > 1.25 * mh2 {
                    out.push(r);
                    Some((b, bh))
                } else {
                    Some((u, mh2))
                }
            }
            None => Some((b, bh)),
        };
    }
    if let Some((r, _)) = cur {
        out.push(r);
    }
    out
}

/// 4점 → [x0, y0, x1, y1]
fn rect_of_poly(p: &[[f32; 2]; 4]) -> [f32; 4] {
    [
        p.iter().map(|q| q[0]).fold(f32::MAX, f32::min),
        p.iter().map(|q| q[1]).fold(f32::MAX, f32::min),
        p.iter().map(|q| q[0]).fold(f32::MIN, f32::max),
        p.iter().map(|q| q[1]).fold(f32::MIN, f32::max),
    ]
}

impl OcrPage {
    /// 세로 좌표에 `k`를 곱한다 (세로를 늘려 OCR한 결과를 원래 좌표로)
    fn scale_y(&mut self, k: f32) {
        for l in self.lines.iter_mut().chain(self.replaced.iter_mut()) {
            for p in &mut l.poly {
                p[1] *= k;
            }
            for b in &mut l.char_boxes {
                b[1] *= k;
                b[3] *= k;
            }
        }
    }
}

impl OcrEngine {
    /// 기본 설정([`OcrOptions::default`])으로
    pub fn new(models: &OcrModels) -> Result<Self, OcrError> {
        Self::with_options(models, OcrOptions::default())
    }

    pub fn with_options(models: &OcrModels, opts: OcrOptions) -> Result<Self, OcrError> {
        for p in [&models.det, &models.rec, &models.dict] {
            if !p.is_file() {
                return Err(OcrError::MissingModel(p.display().to_string()));
            }
        }
        // general 기본값(unclip 2.0, 후보 1000, 최대 4000)에 긴 변 상한·임계값만 바꾼다
        let det = TextDetectionConfig {
            score_threshold: opts.det_thresh,
            box_threshold: opts.det_box_thresh,
            unclip_ratio: 2.0,
            max_candidates: 1000,
            limit_side_len: Some(opts.det_limit_side),
            limit_type: Some(LimitType::Max),
            max_side_len: Some(4000),
        };
        let inner = OAROCRBuilder::new(&models.det, &models.rec, &models.dict)
            .return_word_box(true)
            .text_detection_config(det.clone())
            .build()
            .map_err(|e| OcrError::Build(e.to_string()))?;
        let mut reread_workers = Vec::new();
        if opts.reread_threads > 1 && opts.reread_below > 0.0 && !opts.reread_rec_only {
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
            let intra = (cores / opts.reread_threads).max(1);
            for _ in 0..opts.reread_threads {
                reread_workers.push(
                    OAROCRBuilder::new(&models.det, &models.rec, &models.dict)
                        .return_word_box(true)
                        .text_detection_config(det.clone())
                        .ort_session(OrtSessionConfig::new().with_intra_threads(intra))
                        .build()
                        .map_err(|e| OcrError::Build(e.to_string()))?,
                );
            }
        }
        let rec_only = if opts.reread_rec_only && opts.reread_below > 0.0 {
            let dict = std::fs::read_to_string(&models.dict)
                .map_err(|e| OcrError::Build(e.to_string()))?;
            Some(
                TextRecognitionAdapterBuilder::new()
                    .character_dict(dict.lines().map(str::to_string).collect())
                    .return_word_box(true)
                    .build(models.rec.clone())
                    .map_err(|e| OcrError::Build(e.to_string()))?,
            )
        } else {
            None
        };
        Ok(OcrEngine {
            inner,
            opts,
            det_cfg: det,
            det_probe: None,
            rec_only,
            reread_workers,
            reread: Cell::new((0, 0)),
            reread_wins: Cell::new([0; prep::REREAD_VARIANTS]),
            last: Cell::new(OcrTimes::default()),
        })
    }

    /// 검출 시간을 따로 재도록 같은 모델·설정의 검출기를 하나 더 올린다 (메모리 늘어남, 인식 결과는 같음)
    pub fn enable_det_probe(&mut self, models: &OcrModels) -> Result<(), OcrError> {
        let a = TextDetectionAdapterBuilder::new()
            .with_config(self.det_cfg.clone())
            .build(models.det.clone())
            .map_err(|e| OcrError::Build(e.to_string()))?;
        self.det_probe = Some(a);
        Ok(())
    }

    /// 마지막 인식의 단계별 시간
    pub fn last_times(&self) -> OcrTimes {
        self.last.get()
    }

    /// 재인식에서 채택된 변형별 횟수
    pub fn reread_wins(&self) -> [usize; prep::REREAD_VARIANTS] {
        self.reread_wins.get()
    }

    /// 저신뢰 줄 재인식 누계 (시도한 줄, 바꾼 줄)
    pub fn reread_counts(&self) -> (usize, usize) {
        self.reread.get()
    }

    pub fn options(&self) -> OcrOptions {
        self.opts
    }

    /// 전처리([`OcrOptions`]) 후 인식. 결과 좌표는 입력 이미지 기준
    pub fn recognize(&self, image: RgbImage) -> Result<OcrPage, OcrError> {
        self.recognize_dpi(image, None)
    }

    /// 파일 dpi(가로, 세로)를 알 때: 세로 dpi가 가로보다 많이 낮으면(`fax_restore`) 세로를 늘려 OCR하고 좌표를 되돌린다
    pub fn recognize_dpi(
        &self,
        mut image: RgbImage,
        dpi: Option<(f32, f32)>,
    ) -> Result<OcrPage, OcrError> {
        let (width, height) = image.dimensions();
        let mut times = OcrTimes::default();
        let t = Instant::now();
        if self.opts.red_suppress {
            prep::suppress_red(&mut image);
        }
        let mut stretch = 1.0f32;
        if self.opts.fax_restore {
            if prep::doubled_rows(&image) {
                image = prep::restore_doubled_rows(&image);
            } else if let Some((dx, dy)) = dpi
                && dy < dx * prep::ANISO_MAX_RATIO
            {
                stretch = dx / dy;
                image = prep::stretch_vertical(&image, stretch);
            }
        }
        times.prep = t.elapsed().as_secs_f64();
        if let Some(p) = &self.det_probe {
            let t = Instant::now();
            p.execute(ImageTaskInput::new(vec![image.clone()]), None)
                .map_err(|e| OcrError::Predict(e.to_string()))?;
            times.det_probe = t.elapsed().as_secs_f64();
        }
        let t = Instant::now();
        let mut page = if self.opts.reread_below > 0.0 {
            let mut page = self.recognize_raw(image.clone())?;
            times.ocr = t.elapsed().as_secs_f64();
            let t = Instant::now();
            self.reread_low(&image, &mut page)?;
            times.reread = t.elapsed().as_secs_f64();
            page
        } else {
            let page = self.recognize_raw(image)?;
            times.ocr = t.elapsed().as_secs_f64();
            page
        };
        self.last.set(times);
        if stretch != 1.0 {
            page.scale_y(1.0 / stretch);
        }
        page.width = width;
        page.height = height;
        Ok(page)
    }

    fn recognize_raw(&self, image: RgbImage) -> Result<OcrPage, OcrError> {
        let (width, height) = image.dimensions();
        let results = self
            .inner
            .predict(vec![image])
            .map_err(|e| OcrError::Predict(e.to_string()))?;
        let lines = results
            .iter()
            .flat_map(|r| r.text_regions.iter())
            .filter_map(region_line)
            .collect();
        Ok(OcrPage {
            width,
            height,
            replaced: Vec::new(),
            lines,
        })
    }

    /// 재인식 "인식만": 저신뢰 줄을 줄 4점으로 펴서 자르고([`prep::quad_crop`]) 변형마다 인식기만 돌린다 (검출 없음).
    /// 점수가 원래보다 높고 글자 수가 원래의 80% 이상이면 교체. 글자 박스는 인식기의 글자 중심 위치로 줄 4점 위에 만든다
    fn reread_rec(
        &self,
        rec: &TextRecognitionAdapter,
        img: &RgbImage,
        page: &mut OcrPage,
    ) -> Result<(), OcrError> {
        let mut crops = Vec::new();
        let mut images = Vec::new();
        for li in 0..page.lines.len() {
            if page.lines[li].confidence >= self.opts.reread_below {
                continue;
            }
            if let Some(c) = prep::quad_crop(img, &page.lines[li].poly) {
                images.extend(prep::reread_variants(&c));
                crops.push(li);
            }
        }
        if images.is_empty() {
            return Ok(());
        }
        let per = prep::REREAD_VARIANTS;
        let out = rec
            .execute(ImageTaskInput::new(images), None)
            .map_err(|e| OcrError::Predict(e.to_string()))?;
        let mut replace: Vec<(usize, Vec<OcrLine>)> = Vec::new();
        let mut wins = self.reread_wins.get();
        for (ci, li) in crops.iter().enumerate() {
            let orig = &page.lines[*li];
            let orig_len = core_len(&orig.text);
            let mut best: Option<(f32, usize, usize)> = None;
            for vi in 0..per {
                let k = ci * per + vi;
                let (Some(t), Some(s)) = (out.texts.get(k), out.scores.get(k)) else {
                    continue;
                };
                let n = core_len(t);
                if n == 0 || (n as f32) < 0.8 * orig_len as f32 {
                    continue;
                }
                if *s > orig.confidence && best.is_none_or(|b| *s > b.0) {
                    best = Some((*s, k, vi));
                }
            }
            if let Some((s, k, vi)) = best {
                if let Some(x) = wins.get_mut(vi) {
                    *x += 1;
                }
                let pos = out.char_positions.get(k).map_or(&[][..], |v| v.as_slice());
                replace.push((
                    *li,
                    vec![line_on_quad(&orig.poly, out.texts[k].clone(), s, pos)],
                ));
            }
        }
        self.reread_wins.set(wins);
        let (tried, done) = self.reread.get();
        self.reread.set((tried + crops.len(), done + replace.len()));
        replace.sort_by_key(|x| std::cmp::Reverse(x.0));
        for (li, lines) in replace {
            let old: Vec<OcrLine> = page.lines.splice(li..=li, lines).collect();
            page.replaced.extend(old);
        }
        Ok(())
    }

    /// 신뢰도 < `reread_below` 줄만 잘라(위아래 0.15h·좌우 0.3h 여유) 변형([`prep::reread_variants`])으로 다시 읽고(한 번에 묶어 실행),
    /// 줄 안에 든 결과의 글자 수 가중 신뢰도가 원래보다 높고 글자 수가 원래의 80% 이상이면 그 결과로 바꾼다
    fn reread_low(&self, img: &RgbImage, page: &mut OcrPage) -> Result<(), OcrError> {
        if let Some(rec) = &self.rec_only {
            return self.reread_rec(rec, img, page);
        }
        let (w, h) = img.dimensions();
        let low: Vec<usize> = (0..page.lines.len())
            .filter(|&i| page.lines[i].confidence < self.opts.reread_below)
            .collect();
        if low.is_empty() {
            return Ok(());
        }
        let mut crops = Vec::new(); // (줄 번호, 조각 왼쪽 위, 줄 사각형)
        let mut images = Vec::new();
        for &li in &low {
            let r = rect_of_poly(&page.lines[li].poly);
            let lh = (r[3] - r[1]).max(4.0);
            let x0 = (r[0] - 0.3 * lh).max(0.0).floor();
            let y0 = (r[1] - 0.15 * lh).max(0.0).floor();
            let x1 = (r[2] + 0.3 * lh).min(w as f32).ceil();
            let y1 = (r[3] + 0.15 * lh).min(h as f32).ceil();
            if x1 - x0 < 4.0 || y1 - y0 < 4.0 {
                continue;
            }
            let crop = image::imageops::crop_imm(
                img,
                x0 as u32,
                y0 as u32,
                (x1 - x0) as u32,
                (y1 - y0) as u32,
            )
            .to_image();
            for v in prep::reread_variants(&crop) {
                images.push(v);
            }
            crops.push((li, x0, y0, r));
        }
        let per = images.len() / crops.len().max(1);
        let results = if self.reread_workers.len() > 1 {
            // 조각을 인스턴스 수만큼 연속 구간으로 나눠 동시에 (줄 조각 경계 = 변형 per개 단위), 순서대로 이어 붙임
            let n = self.reread_workers.len();
            let per_chunk = crops.len().div_ceil(n).max(1) * per;
            let mut chunks: Vec<Vec<RgbImage>> = Vec::new();
            let mut it = images.into_iter().peekable();
            while it.peek().is_some() {
                chunks.push(it.by_ref().take(per_chunk).collect());
            }
            let outs: Vec<Result<Vec<_>, OcrError>> = std::thread::scope(|sc| {
                let hs: Vec<_> = chunks
                    .into_iter()
                    .zip(&self.reread_workers)
                    .map(|(c, w)| {
                        sc.spawn(move || w.predict(c).map_err(|e| OcrError::Predict(e.to_string())))
                    })
                    .collect();
                hs.into_iter()
                    .map(|h| {
                        h.join()
                            .unwrap_or_else(|_| Err(OcrError::Predict("재인식 스레드 실패".into())))
                    })
                    .collect()
            });
            let mut all = Vec::new();
            for o in outs {
                all.extend(o?);
            }
            all
        } else {
            self.inner
                .predict(images)
                .map_err(|e| OcrError::Predict(e.to_string()))?
        };
        let mut replace: Vec<(usize, Vec<OcrLine>)> = Vec::new();
        for (ci, (li, x0, y0, r)) in crops.iter().enumerate() {
            let orig = &page.lines[*li];
            let orig_len = core_len(&orig.text);
            let mut best: Option<(f32, Vec<OcrLine>, usize)> = None;
            for (vi, res) in results.iter().skip(ci * per).take(per).enumerate() {
                let lh = r[3] - r[1];
                let lines: Vec<OcrLine> = res
                    .text_regions
                    .iter()
                    .filter_map(region_line)
                    .map(|l| map_line(l, 2.0, *x0, *y0))
                    .filter(|l| {
                        let lr = rect_of_poly(&l.poly);
                        let (cx, cy) = ((lr[0] + lr[2]) / 2.0, (lr[1] + lr[3]) / 2.0);
                        cy >= r[1] && cy <= r[3] && cx >= r[0] - 0.3 * lh && cx <= r[2] + 0.3 * lh
                    })
                    .collect();
                let n: usize = lines.iter().map(|l| core_len(&l.text)).sum();
                if n == 0 || (n as f32) < 0.8 * orig_len as f32 {
                    continue;
                }
                let score = lines
                    .iter()
                    .map(|l| l.confidence * core_len(&l.text) as f32)
                    .sum::<f32>()
                    / n as f32;
                if score > orig.confidence && best.as_ref().is_none_or(|b| score > b.0) {
                    let mut lines = lines;
                    lines.sort_by(|a, b| a.poly[0][0].total_cmp(&b.poly[0][0]));
                    best = Some((score, lines, vi));
                }
            }
            if let Some((_, lines, vi)) = best {
                let mut w = self.reread_wins.get();
                if let Some(x) = w.get_mut(vi) {
                    *x += 1;
                }
                self.reread_wins.set(w);
                replace.push((*li, lines));
            }
        }
        let (tried, done) = self.reread.get();
        self.reread.set((tried + crops.len(), done + replace.len()));
        // 뒤에서부터 바꿔 앞 번호가 밀리지 않게
        replace.sort_by_key(|x| std::cmp::Reverse(x.0));
        for (li, lines) in replace {
            let old: Vec<OcrLine> = page.lines.splice(li..=li, lines).collect();
            page.replaced.extend(old);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_on_quad_places_chars_by_rec_positions() {
        let poly = [[100.0, 10.0], [200.0, 10.0], [200.0, 30.0], [100.0, 30.0]];
        let l = line_on_quad(&poly, "가나".into(), 0.9, &[0.25, 0.75]);
        assert_eq!(l.char_boxes.len(), 2);
        assert_eq!(l.char_boxes[0], [100.0, 10.0, 150.0, 30.0]);
        assert_eq!(l.char_boxes[1], [150.0, 10.0, 200.0, 30.0]);
        // 위치 수가 다르면 균등 분할
        let l = line_on_quad(&poly, "가나다다".into(), 0.9, &[0.5]);
        assert_eq!(l.char_boxes[1], [125.0, 10.0, 150.0, 30.0]);
    }

    #[test]
    fn map_line_converts_crop_coordinates_to_page() {
        let l = OcrLine {
            text: "가".into(),
            confidence: 1.0,
            poly: [[0.0, 0.0], [20.0, 0.0], [20.0, 10.0], [0.0, 10.0]],
            char_boxes: vec![[0.0, 0.0, 20.0, 10.0]],
        };
        let m = map_line(l, 2.0, 100.0, 50.0);
        assert_eq!(m.poly[2], [110.0, 55.0]);
        assert_eq!(m.char_boxes[0], [100.0, 50.0, 110.0, 55.0]);
        assert_eq!(rect_of_poly(&m.poly), [100.0, 50.0, 110.0, 55.0]);
    }

    #[test]
    fn scale_y_maps_stretched_coordinates_back() {
        let mut page = OcrPage {
            width: 10,
            height: 100,
            replaced: Vec::new(),
            lines: vec![OcrLine {
                text: "가".into(),
                confidence: 1.0,
                poly: [[0.0, 40.0], [10.0, 40.0], [10.0, 60.0], [0.0, 60.0]],
                char_boxes: vec![[0.0, 40.0, 10.0, 60.0]],
            }],
        };
        page.scale_y(0.5);
        assert_eq!(page.lines[0].poly[0][1], 20.0);
        assert_eq!(page.lines[0].char_boxes[0], [0.0, 20.0, 10.0, 30.0]);
    }

    #[test]
    fn fit_box_follows_skewed_line() {
        // 오른쪽으로 40px 내려가는 줄 (높이 30)
        let poly = [[0.0, 0.0], [400.0, 40.0], [400.0, 70.0], [0.0, 30.0]];
        let b = fit_box_to_poly(&poly, [0.0, 0.0, 20.0, 70.0]);
        assert!(b[1] <= 0.5 && (b[3] - 32.0).abs() < 0.5, "{b:?}");
        let b = fit_box_to_poly(&poly, [380.0, 0.0, 400.0, 70.0]);
        assert!(
            (b[1] - 38.0).abs() < 0.5 && (b[3] - 70.0).abs() < 0.5,
            "{b:?}"
        );
    }

    #[test]
    fn segments_split_when_skewed() {
        // 반듯한 줄 → 한 묶음
        let flat: Vec<[f32; 4]> = (0..10)
            .map(|i| [i as f32 * 20.0, 0.0, i as f32 * 20.0 + 20.0, 30.0])
            .collect();
        assert_eq!(segment_rects(flat).len(), 1);
        // 글자마다 4px씩 내려감 → 여러 묶음, 묶음 높이 제한
        let skew: Vec<[f32; 4]> = (0..10)
            .map(|i| {
                let y = i as f32 * 4.0;
                [i as f32 * 20.0, y, i as f32 * 20.0 + 20.0, y + 30.0]
            })
            .collect();
        let s = segment_rects(skew);
        assert!(s.len() > 1);
        assert!(s.iter().all(|r| r[3] - r[1] <= 30.0 * 1.25));
    }
}
