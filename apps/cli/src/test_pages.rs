//! `run-images --masked-out` 폴더에 쪽마다 채점 결과를 남긴다 (테스트 결과 화면 `data/test_results.html`용).
//!
//! - `test_run.json`: 실행 정보 (세트·규칙 팩·변경 사항·실행 ID). 시작할 때 `running`으로 쓰고 끝나면 `done`으로 다시 쓴다
//! - `test_pages.jsonl`: 쪽 하나에 한 줄 — 원본·결과 그림 이름, 마스크 사각형, 정답 박스마다 가림 비율과 상태
//! - 쪽 그림: 가린 결과 `{이름}.png`, 확인용 `{이름}_check.png`, PDF 세트는 원본 래스터 `{이름}_orig.png`도
//!
//! 값 원문은 쓰지 않는다. 정답 값은 화면 색인을 만들 때 라벨 JSON에서 붙인다.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use eval::image::{PageRun, quad_coverage, scored_label, span_outcomes};
use image::RgbImage;
use image::codecs::jpeg::JpegEncoder;
use pii_core::DocLabel;
use rulepack::RulePack;
use serde::Serialize;

/// 정답 박스를 가렸다고 보는 가림 비율 (`eval::image::score_page`와 같은 기준)
const COVER_MIN: f64 = 0.9;
/// 가리면 안 되는 박스를 가렸다고 보는 가림 비율 (사업주 서명란·하드네거티브)
const OVER_MIN: f64 = 0.5;
const JPG_QUALITY: u8 = 85;

/// 실행 정보 (`test_run.json`)
#[derive(Serialize)]
pub struct RunInfo {
    /// running / done
    pub state: &'static str,
    /// 실행 기록 ID (`results/runs/…`). 끝나야 정해진다
    pub run_id: Option<String>,
    /// 시작 시각 (한국 시간)
    pub started: String,
    /// 세트 폴더 (절대 경로)
    pub set: String,
    pub pack: String,
    pub note: String,
    pub slm: bool,
    /// 쪽 그림 확장자 (png / jpg)
    pub image_ext: &'static str,
    pub docs: usize,
    pub pages: usize,
}

/// 원본 쪽 그림이 어디에 있나
pub enum Orig<'a> {
    /// 세트 폴더 안의 그림 파일 (세트 폴더 기준 이름)
    SetFile(&'a str),
    /// PDF에서 뽑은 래스터 — 결과 폴더에 저장한다
    Raster(&'a RgbImage),
}

#[derive(Serialize)]
struct BoxRow {
    /// 라벨 JSON `boxes`의 번호
    i: usize,
    /// span / span_off / sign / sign_keep / neg / attr
    role: &'static str,
    /// ok(가림) / miss(놓침) / over(가리면 안 되는데 가림) / none
    state: &'static str,
    cov: f32,
}

#[derive(Serialize)]
struct SpanRow {
    id: u32,
    label: String,
    in_text: bool,
    failure: Option<&'static str>,
}

#[derive(Serialize)]
struct PageRow<'a> {
    doc: &'a str,
    /// 1부터
    page: u32,
    width: u32,
    height: u32,
    orig: String,
    /// `orig`가 세트 폴더 기준이면 true, 결과 폴더 기준이면 false
    orig_in_set: bool,
    masked: String,
    /// 양식 이름 — 정답 라벨이 없는 실행(`mask-files`)에서만 쓴다. 라벨이 있으면 세트 manifest에서 읽는다
    #[serde(skip_serializing_if = "Option::is_none")]
    form: Option<&'a str>,
    /// [x0, y0, x1, y1]
    rects: Vec<[i32; 4]>,
    /// `rects`와 같은 순서의 출처
    rect_sources: &'a [String],
    boxes: Vec<BoxRow>,
    spans: Vec<SpanRow>,
}

pub struct Recorder {
    dir: PathBuf,
    pages: File,
    info: RunInfo,
    jpg: bool,
}

impl Recorder {
    pub fn create(dir: &Path, mut info: RunInfo, jpg: bool) -> Result<Self> {
        fs::create_dir_all(dir)?;
        info.image_ext = if jpg { "jpg" } else { "png" };
        let pages = File::create(dir.join("test_pages.jsonl")).context("test_pages.jsonl")?;
        let rec = Recorder {
            dir: dir.to_path_buf(),
            pages,
            info,
            jpg,
        };
        rec.write_info()?;
        Ok(rec)
    }

    fn write_info(&self) -> Result<()> {
        fs::write(
            self.dir.join("test_run.json"),
            serde_json::to_vec_pretty(&self.info)?,
        )
        .context("test_run.json")
    }

    fn save_image(&self, img: &RgbImage, name: &str) -> Result<String> {
        let file = format!("{name}.{}", self.info.image_ext);
        let path = self.dir.join(&file);
        if self.jpg {
            let mut w = BufWriter::new(File::create(&path)?);
            img.write_with_encoder(JpegEncoder::new_with_quality(&mut w, JPG_QUALITY))?;
            w.flush()?;
        } else {
            img.save(&path)?;
        }
        Ok(file)
    }

    /// 쪽 하나의 결과 그림과 채점 기록을 쓴다. `name` = 결과 파일 이름의 앞부분 (확장자 없음)
    pub fn save_page(
        &mut self,
        label: &DocLabel,
        page_no: u32,
        run: &PageRun,
        pack: &RulePack,
        name: &str,
        orig: Orig,
    ) -> Result<()> {
        let masked = self.save_image(&run.masked, name)?;
        if !self.jpg {
            eval::image::overlay(&run.masked, label, page_no, &run.rects, pack)
                .save(self.dir.join(format!("{name}_check.png")))?;
        }
        let (orig, orig_in_set) = self.save_orig(orig, name)?;
        let row = PageRow {
            doc: &label.doc_id,
            page: page_no + 1,
            width: run.masked.width(),
            height: run.masked.height(),
            orig,
            orig_in_set,
            masked,
            form: None,
            rects: round_rects(run),
            rect_sources: &run.rect_sources,
            boxes: box_rows(label, page_no, run, pack),
            spans: span_outcomes(label, page_no, run, pack)
                .into_iter()
                .map(|o| SpanRow {
                    id: o.span_id,
                    label: eval::label_key(o.label),
                    in_text: o.in_text,
                    failure: o.failure,
                })
                .collect(),
        };
        self.write_row(&row)
    }

    /// 정답 라벨이 없는 문서의 쪽 (`mask-files`): 결과 그림과 마스크 사각형만 남긴다.
    /// 잘 가렸는지는 사람이 `grade` 화면에서 표시한다
    pub fn save_page_unlabeled(
        &mut self,
        form: &str,
        doc: &str,
        page_no: u32,
        run: &PageRun,
        name: &str,
        orig: Orig,
    ) -> Result<()> {
        let masked = self.save_image(&run.masked, name)?;
        let (orig, orig_in_set) = self.save_orig(orig, name)?;
        let row = PageRow {
            doc,
            page: page_no + 1,
            width: run.masked.width(),
            height: run.masked.height(),
            orig,
            orig_in_set,
            masked,
            form: Some(form),
            rects: round_rects(run),
            rect_sources: &run.rect_sources,
            boxes: Vec::new(),
            spans: Vec::new(),
        };
        self.write_row(&row)
    }

    fn save_orig(&self, orig: Orig, name: &str) -> Result<(String, bool)> {
        Ok(match orig {
            Orig::SetFile(f) => (f.to_string(), true),
            Orig::Raster(img) => (self.save_image(img, &format!("{name}_orig"))?, false),
        })
    }

    fn write_row(&mut self, row: &PageRow) -> Result<()> {
        // 쪽마다 바로 쓴다 — 긴 실행 중에도 화면에서 볼 수 있게
        let mut line = serde_json::to_vec(row)?;
        line.push(b'\n');
        self.pages.write_all(&line)?;
        self.info.pages += 1;
        Ok(())
    }

    pub fn doc_done(&mut self) {
        self.info.docs += 1;
    }

    pub fn finish(mut self, run_id: String) -> Result<()> {
        self.info.state = "done";
        self.info.run_id = Some(run_id);
        self.write_info()
    }
}

fn round_rects(run: &PageRun) -> Vec<[i32; 4]> {
    run.rects
        .iter()
        .map(|r| r.map(|v| v.round() as i32))
        .collect()
}

/// 이 쪽의 정답 박스마다 역할과 상태 (`eval::image::score_page`·`overlay`와 같은 기준)
fn box_rows(label: &DocLabel, page_no: u32, run: &PageRun, pack: &RulePack) -> Vec<BoxRow> {
    let mut out = Vec::new();
    for (i, b) in label.boxes.iter().enumerate() {
        if b.page != page_no {
            continue;
        }
        let cov = quad_coverage(&b.poly, &run.rects);
        let must = |role| {
            let state = if cov >= COVER_MIN { "ok" } else { "miss" };
            (role, state)
        };
        let keep = |role| {
            let state = if cov >= OVER_MIN { "over" } else { "none" };
            (role, state)
        };
        let (role, state) = if b.kind.is_some() {
            let owner = b
                .owner
                .map_or("unknown".to_string(), |o| format!("{o:?}").to_lowercase());
            if pack.masks_signature(&owner) {
                must("sign")
            } else {
                keep("sign_keep")
            }
        } else if b.negative_id.is_some() {
            keep("neg")
        } else if let Some(id) = b.span_id {
            let scored = label
                .spans
                .iter()
                .find(|s| s.id == id)
                .is_some_and(|s| scored_label(pack, s.label));
            if scored {
                must("span")
            } else {
                ("span_off", "none")
            }
        } else {
            ("attr", "none")
        };
        out.push(BoxRow {
            i,
            role,
            state,
            cov: cov as f32,
        });
    }
    out
}
