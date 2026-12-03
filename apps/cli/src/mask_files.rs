//! `pii-mask mask-files` — 정답 라벨이 없는 PDF·그림을 가려서 채점용 결과 폴더를 만든다.
//!
//! 입력 폴더는 양식마다 하위 폴더를 둔다. 하위 폴더 이름이 양식 이름이 된다.
//!
//! ```text
//! data/forms_in/이력서/a.pdf
//! data/forms_in/주민등록등본/b.jpg
//! data/forms_in/c.png            ← 하위 폴더 밖의 파일은 "미분류"
//! ```
//!
//! 결과 폴더에는 `run-images --masked-out`과 같은 형식(`test_run.json`·`test_pages.jsonl`·쪽 그림)으로 쓴다.
//! 정답이 없으니 놓침·과하게 가림은 계산하지 않고, 사람이 `pii-mask grade` 화면에서 표시한다.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use eval::Pipeline;
use eval::image::{DiffStats, ocr_image, process_page, vlm_read_page};

use crate::test_pages::{self, Orig};

pub struct Options {
    pub input: PathBuf,
    pub out: PathBuf,
    pub pack: PathBuf,
    /// SLM llama-server (없거나 응답 없으면 규칙·NER만)
    pub slm_url: Option<String>,
    /// VLM 줄 읽기 llama-server (없거나 응답 없으면 OCR 글 그대로)
    pub vl_url: Option<String>,
    pub vlm_read_below: f32,
    /// 민감정보 다섯 종류를 켜거나 끔 (없으면 팩 정책대로)
    pub sensitive: Option<bool>,
    pub ocr: ocr::OcrOptions,
    pub note: String,
}

/// PDF 래스터 해상도 (run-images·serve와 같음)
const PDF_DPI: f32 = 200.0;
/// PDF 쪽 텍스트 레이어 글자(공백 제외)가 이보다 적으면 스캔 쪽으로 보고 OCR (serve와 같음)
const MIN_TEXT_LAYER_CHARS: usize = 20;
/// 하위 폴더 밖에 있는 파일의 양식 이름
const NO_FORM: &str = "미분류";

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Pdf,
    Image,
}

struct Input {
    form: String,
    /// 입력 폴더 기준 경로 (`/` 구분)
    rel: String,
    /// 확장자를 뺀 파일 이름
    stem: String,
    kind: Kind,
}

fn kind_of(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => Some(Kind::Pdf),
        "png" | "jpg" | "jpeg" => Some(Kind::Image),
        _ => None,
    }
}

/// 폴더 바로 아래의 PDF·그림 파일 (이름순)
fn files_in(dir: &Path, form: &str, prefix: &str, out: &mut Vec<Input>) -> Result<()> {
    let mut names: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("폴더를 읽지 못했습니다: {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    names.sort();
    for p in names {
        let (Some(kind), Some(name), Some(stem)) = (
            kind_of(&p),
            p.file_name().and_then(|n| n.to_str()),
            p.file_stem().and_then(|n| n.to_str()),
        ) else {
            continue;
        };
        out.push(Input {
            form: form.to_string(),
            rel: format!("{prefix}{name}"),
            stem: stem.to_string(),
            kind,
        });
    }
    Ok(())
}

fn collect(input: &Path) -> Result<Vec<Input>> {
    let mut out = Vec::new();
    files_in(input, NO_FORM, "", &mut out)?;
    let mut dirs: Vec<PathBuf> = fs::read_dir(input)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for d in dirs {
        let Some(form) = d.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        files_in(&d, form, &format!("{form}/"), &mut out)?;
    }
    Ok(out)
}

struct Ctx {
    pipe: Pipeline,
    engine: ocr::OcrEngine,
    pdfium: pdfium_render::prelude::Pdfium,
    stats: DiffStats,
}

impl Ctx {
    /// 파일 하나를 가리고 쪽마다 기록한다. 쪽 수를 돌려준다
    fn run_file(
        &mut self,
        input: &Path,
        f: &Input,
        rec: &mut test_pages::Recorder,
    ) -> Result<usize> {
        let path = input.join(&f.rel);
        // 결과 파일 이름: 양식이 달라도 겹치지 않게 양식 이름을 앞에 붙인다
        let base = format!("{}__{}", f.form, f.stem);
        if f.kind == Kind::Image {
            let (img, mut text, _, _) = ocr_image(&self.engine, &path, &mut self.stats)?;
            vlm_read_page(&self.pipe, &img, &mut text, &mut self.stats)?;
            let run = process_page(&mut self.pipe, &img, text, &mut self.stats)?;
            debug_page(&f.rel, &run);
            rec.save_page_unlabeled(&f.form, &f.rel, 0, &run, &base, Orig::SetFile(&f.rel))?;
            return Ok(1);
        }
        let bytes = fs::read(&path)?;
        let pages = mask::read_pdf(&self.pdfium, &bytes, PDF_DPI)?;
        let n = pages.len();
        for (i, p) in pages.into_iter().enumerate() {
            let chars: usize = p
                .text
                .lines
                .iter()
                .map(|l| l.text.chars().filter(|c| !c.is_whitespace()).count())
                .sum();
            let text = if chars >= MIN_TEXT_LAYER_CHARS {
                p.text
            } else {
                // 스캔한 PDF: 텍스트 레이어가 없으니 래스터를 OCR
                let mut t = self
                    .engine
                    .recognize_dpi(p.image.clone(), Some((PDF_DPI, PDF_DPI)))?;
                vlm_read_page(&self.pipe, &p.image, &mut t, &mut self.stats)?;
                t
            };
            let run = process_page(&mut self.pipe, &p.image, text, &mut self.stats)?;
            eprintln!("PAGE {} {}", f.rel, i + 1);
            debug_page(&f.rel, &run);
            rec.save_page_unlabeled(
                &f.form,
                &f.rel,
                i as u32,
                &run,
                &format!("{base}_p{}", i + 1),
                Orig::Raster(&p.image),
            )?;
        }
        Ok(n)
    }
}

/// 개발 확인용: `PII_DEBUG` 값이 파일 경로에 들어 있으면 OCR 줄·마스크 사각형 출처·탐지를 stderr로 낸다
fn debug_page(rel: &str, run: &eval::image::PageRun) {
    // 개발 확인용 (가짜 값을 채운 세트): OCR 줄과 마스크 사각형 출처
    if std::env::var("PII_DEBUG").is_ok_and(|v| rel.contains(&v)) {
        for l in &run.text.lines {
            let r = l.poly;
            eprintln!(
                "LINE x={:.0} y={:.0} w={:.0} conf={:.2} {:?}",
                r[0][0],
                r[0][1],
                r[1][0] - r[0][0],
                l.confidence,
                l.text
            );
        }
        for (r, src) in run.rects.iter().zip(&run.rect_sources) {
            eprintln!("RECT {:.0?} {src}", r);
        }
        let chars: Vec<char> = run.page_text.chars().collect();
        for d in &run.detections {
            let (a, b) = (d.start.0.min(chars.len()), d.end.0.min(chars.len()));
            let ctx: String = chars[a.saturating_sub(12)..a].iter().collect();
            let val: String = chars[a..b].iter().collect();
            let post: String = chars[b..(b + 8).min(chars.len())].iter().collect();
            eprintln!("DET {:?}/{:?} {ctx:?} [{val}] {post:?}", d.label, d.detector);
        }
    }
}

pub fn run(o: &Options) -> Result<()> {
    let files = collect(&o.input)?;
    if files.is_empty() {
        anyhow::bail!(
            "PDF·PNG·JPG 파일이 없습니다: {} (양식마다 하위 폴더를 만들고 그 안에 파일을 넣습니다)",
            o.input.display()
        );
    }
    let root = Path::new(".");
    let ready = |url: &Option<String>, what: &str| {
        url.clone().filter(|u| {
            let ok = eval::server_ready(u);
            if !ok {
                eprintln!("{what} 서버({u}) 응답 없음 → 쓰지 않고 진행합니다");
            }
            ok
        })
    };
    let slm_url = ready(&o.slm_url, "SLM");
    eprintln!("모델을 올리는 중…");
    let mut pipe = Pipeline::new(
        &root.join(&o.pack),
        Some(&root.join("models/ner/koelectra-ko-pii-ner")),
        slm_url.as_deref(),
    )?;
    if let Some(slm) = pipe.slm.take() {
        // serve와 같은 구성 (특약 구역 전체를 SLM에)
        pipe.slm = Some(slm.with_section("특약"));
    }
    if let Some(on) = o.sensitive {
        pipe.set_sensitive(on);
    }
    if pipe.masks_sensitive() && pipe.slm.is_none() {
        eprintln!("민감정보를 가리는 설정이지만 SLM이 없어 민감정보는 찾지 못합니다");
    }
    if let Some(u) = ready(&o.vl_url, "VLM") {
        pipe.vlm_read = Some(eval::VlClient::new(&u)?);
        pipe.vlm_read_below = o.vlm_read_below;
    }
    let models = ocr::OcrModels::in_dir(&root.join("models/ocr/monkt"));
    let engine = ocr::OcrEngine::with_options(&models, o.ocr)?;
    let pdfium = mask::bind_pdfium(root)?;

    let (date, time) = eval::runlog::now_kst();
    let info = test_pages::RunInfo {
        state: "running",
        run_id: None,
        started: format!("{date} {time}"),
        set: std::path::absolute(&o.input)?
            .display()
            .to_string()
            .replace('\\', "/"),
        pack: pipe.pack.id(),
        note: o.note.clone(),
        slm: pipe.slm.is_some() && pipe.masks_sensitive(),
        image_ext: "jpg",
        docs: 0,
        pages: 0,
    };
    let mut rec = test_pages::Recorder::create(&o.out, info, true)?;
    let mut ctx = Ctx {
        pipe,
        engine,
        pdfium,
        stats: DiffStats::default(),
    };
    let (mut pages, mut failed) = (0usize, 0usize);
    let total = files.len();
    for (i, f) in files.iter().enumerate() {
        let t = Instant::now();
        match ctx.run_file(&o.input, f, &mut rec) {
            Ok(n) => {
                pages += n;
                rec.doc_done();
                eprintln!(
                    "[{}/{total}] {} — {n}쪽 {:.1}초",
                    i + 1,
                    f.rel,
                    t.elapsed().as_secs_f64()
                );
            }
            Err(e) => {
                failed += 1;
                eprintln!("[{}/{total}] {} — 건너뜀: {e:#}", i + 1, f.rel);
            }
        }
    }
    rec.finish(format!("mask-files-{date}-{time}"))?;
    eprintln!(
        "끝: 문서 {}건 {pages}쪽{} → {}",
        total - failed,
        if failed > 0 {
            format!(" (실패 {failed}건)")
        } else {
            String::new()
        },
        o.out.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_come_from_subfolders() {
        let dir = std::env::temp_dir().join(format!("pii_mask_files_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("이력서")).unwrap();
        fs::write(dir.join("c.PNG"), b"").unwrap();
        fs::write(dir.join("메모.txt"), b"").unwrap();
        fs::write(dir.join("이력서").join("a.pdf"), b"").unwrap();
        let got = collect(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let rows: Vec<(&str, &str)> = got
            .iter()
            .map(|f| (f.form.as_str(), f.rel.as_str()))
            .collect();
        assert_eq!(rows, vec![(NO_FORM, "c.PNG"), ("이력서", "이력서/a.pdf")]);
        assert!(got[1].kind == Kind::Pdf && got[1].stem == "a");
    }
}
