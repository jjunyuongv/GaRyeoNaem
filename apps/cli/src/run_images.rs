//! `pii-mask run-images` — 이미지·PDF 세트 엔드투엔드 (8~12단계 개발 확인, 13단계 E5a·E5b)
//!
//! D0: PDF 텍스트 레이어 + 래스터(200dpi) → 탐지 → 마스킹 → 이미지만으로 새 PDF
//! D1~D4: 쪽 이미지 OCR → 탐지 → 서명란 → 마스킹
//! 결과 JSON(통계만)과, 원하면 마스킹 결과 파일을 쓴다. 쪽당 시간은 순차 처리로 잰다 (기기 조건과 같게)

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use eval::Pipeline;
use eval::image::{
    DiffStats, PageTimes, STAGES, ocr_image, process_page, process_page_vlm, score_page,
    vlm_read_page,
};
use pii_core::DocLabel;

use crate::test_pages;

pub struct Options {
    pub set: PathBuf,
    pub out: PathBuf,
    pub masked_out: Option<PathBuf>,
    /// 마스킹 결과 그림을 JPG로 쓰고 확인용 `_check.png`는 쓰지 않음 (`--masked-jpg`)
    pub masked_jpg: bool,
    pub slm_url: Option<String>,
    pub note: String,
    pub slm_section: bool,
    /// 민감정보 다섯 종류를 켜거나 끔 (없으면 팩 정책대로)
    pub sensitive: Option<bool>,
    /// 규칙 팩 TOML
    pub pack: PathBuf,
    /// OCR 전처리·검출 설정
    pub ocr: ocr::OcrOptions,
    /// 단계별 시간 측정 (`--stage-timing`)
    pub stage_timing: bool,
    /// PaddleOCR-VL 줄 재읽기 (`--vl`, 팩 `[vl]` 필요)
    pub vl_url: Option<String>,
    /// VL 줄 재읽기 프롬프트: None = PaddleOCR-VL `OCR:`, Some("qwen") = 범용 VLM용 (비교 C2)
    pub vl_prompt: Option<String>,
    /// OCR 오인식 보정 탐지 (비교 C1, SLM 서버 필요)
    pub slm_fix: bool,
    /// VLM 직접 추출 (비교 B, SLM 서버가 mmproj로 떠 있어야 함) — OCR·규칙·NER·서명란을 쓰지 않음
    pub vlm_direct: bool,
    /// VLM 줄 읽기 (비교 D): `vl_url`의 VLM이 OCR 검출 줄마다 글을 다시 읽음 — `--vl` 재읽기와 같이 쓸 수 없음
    pub vlm_read: bool,
    /// VLM 줄 읽기 대상 OCR 신뢰도 기준 (0 = 모든 줄)
    pub vlm_read_below: f32,
}

#[derive(serde::Serialize)]
struct Output {
    set: String,
    conditions: BTreeMap<String, String>,
    model_load_secs: f64,
    peak_working_set_mb_self: Option<f64>,
    peak_working_set_mb_llama_server: Option<f64>,
    /// PaddleOCR-VL llama-server (`--vl`일 때)
    #[serde(skip_serializing_if = "Option::is_none")]
    peak_working_set_mb_vl_server: Option<f64>,
    by_difficulty: BTreeMap<String, DiffStats>,
    /// 레이아웃별 (관리자 페이지 표용, 채점 항목만)
    by_layout: BTreeMap<String, DiffStats>,
}

/// Windows 프로세스 최대 작업 집합 (PowerShell로 조회, MB)
fn peak_mb(pid: u32) -> Option<f64> {
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!("(Get-Process -Id {pid}).PeakWorkingSet64"),
        ])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<f64>()
        .ok()
        .map(|b| b / 1048576.0)
}

/// 주소(`http://127.0.0.1:8089`)의 포트에서 듣는 프로세스 (llama-server가 둘이면 SLM·VL을 포트로 가름)
fn server_pid(url: &str) -> Option<u32> {
    let port: u16 = url.trim_end_matches('/').rsplit(':').next()?.parse().ok()?;
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!(
                "(Get-NetTCPConnection -LocalPort {port} -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1).OwningProcess"
            ),
        ])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

pub fn run(o: &Options) -> Result<()> {
    let root = Path::new(".");
    let t_load = Instant::now();
    let mut pipe = Pipeline::new(
        &root.join(&o.pack),
        Some(&root.join("models/ner/koelectra-ko-pii-ner")),
        o.slm_url.as_deref(),
    )?;
    if let Some(on) = o.sensitive {
        pipe.set_sensitive(on);
    }
    if let Some(u) = &o.vl_url {
        let c = eval::VlClient::new(u)?;
        let c = match o.vl_prompt.as_deref() {
            None => c,
            Some("qwen") => c.with_prompt(eval::QWEN_LINE_PROMPT),
            Some(x) => anyhow::bail!("--vl-prompt는 qwen만 받습니다: {x}"),
        };
        if o.vlm_read {
            pipe.vlm_read = Some(c);
            pipe.vlm_read_below = o.vlm_read_below;
        } else {
            if pipe.pack.vl.is_none() {
                anyhow::bail!("--vl에는 규칙 팩 [vl] 절이 필요합니다");
            }
            pipe.vl = Some(c);
        }
    }
    if o.slm_fix || o.vlm_direct {
        let u = o.slm_url.as_deref().context(
            "--slm-fix·--vlm-direct에는 SLM 서버가 필요합니다 (--no-slm과 같이 쓸 수 없음)",
        )?;
        if o.slm_fix {
            pipe.ocr_fix = Some((eval::OcrFixClient::new(u)?, eval::FixOptions::DEFAULT));
        }
        if o.vlm_direct {
            pipe.vlm = Some((eval::VlmClient::new(u)?, eval::VlmOptions::DEFAULT));
        }
    }
    if o.slm_section
        && let Some(slm) = pipe.slm.take()
    {
        // E4b 구성: 특약 구역 전체 줄을 SLM에
        pipe.slm = Some(slm.with_section("특약"));
    }
    let models = ocr::OcrModels::in_dir(&root.join("models/ocr/monkt"));
    let mut engine = ocr::OcrEngine::with_options(&models, o.ocr)?;
    // 단계별 시간(--stage-timing): 검출 시간을 따로 재는 검출기 (측정 시간은 쪽당 시간에서 뺌, 메모리 늘어남)
    if o.stage_timing {
        engine.enable_det_probe(&models)?;
    }
    let pdfium = mask::bind_pdfium(root)?;
    let model_load_secs = t_load.elapsed().as_secs_f64();
    // 결과 폴더: 쪽 그림과 쪽별 채점 기록 (테스트 결과 화면용)
    let mut recorder = match &o.masked_out {
        Some(d) => {
            let (date, time) = eval::runlog::now_kst();
            let info = test_pages::RunInfo {
                state: "running",
                run_id: None,
                started: format!("{date} {time}"),
                set: std::path::absolute(&o.set)?
                    .display()
                    .to_string()
                    .replace('\\', "/"),
                pack: pipe.pack.id(),
                note: o.note.clone(),
                slm: o.slm_url.is_some(),
                image_ext: "png",
                docs: 0,
                pages: 0,
            };
            Some(test_pages::Recorder::create(d, info, o.masked_jpg)?)
        }
        None => None,
    };
    let manifest = fs::read_to_string(o.set.join("manifest.jsonl")).context("manifest.jsonl")?;
    let mut by: BTreeMap<String, DiffStats> = BTreeMap::new();
    let mut by_layout: BTreeMap<String, DiffStats> = BTreeMap::new();
    let t_all = Instant::now();
    for (n, line) in manifest
        .lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
    {
        let m: serde_json::Value = serde_json::from_str(line)?;
        let label_file = m["label_file"].as_str().unwrap_or_default();
        let label: DocLabel = serde_json::from_str(&fs::read_to_string(o.set.join(label_file))?)?;
        let diff = label.difficulty.clone();
        let stats = by.entry(diff.clone()).or_default();
        stats.docs += 1;
        let layout_stats = by_layout.entry(label.layout.clone()).or_default();
        layout_stats.docs += 1;
        let mut doc_secs = 0.0;
        if let Some(pdf) = m["pdf"].as_str() {
            let bytes = fs::read(o.set.join(pdf))?;
            let t = Instant::now();
            let pages = mask::read_pdf(&pdfium, &bytes, 200.0)?;
            let read = t.elapsed().as_secs_f64();
            stats.extract_secs += read;
            let mut masked_pages = Vec::new();
            let n_pages = pages.len().max(1);
            let per_read = read / n_pages as f64;
            let mut page_times = Vec::new();
            for (i, p) in pages.into_iter().enumerate() {
                let t = Instant::now();
                let run = if o.vlm_direct {
                    process_page_vlm(&pipe, &p.image, stats)?
                } else {
                    process_page(&mut pipe, &p.image, p.text, stats)?
                };
                let secs = t.elapsed().as_secs_f64() + per_read;
                stats.page_secs.push(secs);
                stats.pages += 1;
                doc_secs += secs;
                let mut times = run.times;
                times.0[PageTimes::PRE] = per_read;
                score_page(&label, i as u32, &run, &pipe.pack, stats);
                layout_stats.pages += 1;
                score_page(&label, i as u32, &run, &pipe.pack, layout_stats);
                let ts = Instant::now();
                if let Some(rec) = recorder.as_mut() {
                    let stem = pdf.trim_end_matches(".pdf");
                    rec.save_page(
                        &label,
                        i as u32,
                        &run,
                        &pipe.pack,
                        &format!("{stem}_p{}", i + 1),
                        test_pages::Orig::Raster(&p.image),
                    )?;
                }
                times.0[PageTimes::SAVE] = ts.elapsed().as_secs_f64();
                page_times.push(times);
                masked_pages.push(run.masked);
            }
            // 마스킹 결과 PDF (래스터 이미지만) — 문서 처리 시간에 포함, 단계 시간은 "저장"에 쪽마다 나눠 넣음
            let t = Instant::now();
            let out_pdf = mask::image_pdf(&masked_pages, 200.0)?;
            let pdf_secs = t.elapsed().as_secs_f64();
            doc_secs += pdf_secs;
            let ts = Instant::now();
            if let Some(d) = &o.masked_out {
                fs::write(d.join(pdf), out_pdf)?;
            }
            let write_secs = ts.elapsed().as_secs_f64();
            for mut times in page_times {
                times.0[PageTimes::SAVE] += (pdf_secs + write_secs) / n_pages as f64;
                if o.stage_timing {
                    stats.push_times(&times);
                }
            }
        } else {
            for (i, pg) in m["pages"].as_array().into_iter().flatten().enumerate() {
                let file = pg["file"].as_str().unwrap_or_default();
                let t = Instant::now();
                let (run, ocr_times, probe) = if o.vlm_direct {
                    // VLM 직접 추출: OCR 없이 이미지만
                    let ti = Instant::now();
                    let img = image::open(o.set.join(file))
                        .with_context(|| format!("이미지 열기 실패: {file}"))?
                        .to_rgb8();
                    let mut t0 = PageTimes::default();
                    t0.0[PageTimes::PRE] = ti.elapsed().as_secs_f64();
                    let run = process_page_vlm(&pipe, &img, stats)?;
                    (run, t0, 0.0)
                } else {
                    let (img, mut text, mut ocr_times, probe) =
                        ocr_image(&engine, &o.set.join(file), stats)?;
                    // 비교 D: OCR 검출 줄의 글을 VLM이 다시 읽음 (D0 PDF 텍스트 레이어는 그대로)
                    ocr_times.0[PageTimes::VL] += vlm_read_page(&pipe, &img, &mut text, stats)?;
                    let run = process_page(&mut pipe, &img, text, stats)?;
                    (run, ocr_times, probe)
                };
                let mut times = ocr_times;
                times.add(&run.times);
                // 개발 확인용 (합성 데이터): 큰 마스크 사각형과 그 탐지
                if std::env::var("PII_DEBUG").is_ok_and(|v| file.starts_with(&v)) {
                    for l in &run.text.lines {
                        let r = l.poly;
                        eprintln!(
                            "LINE h={:.0} w={:.0} conf={:.2} poly={:.0?} {:?}",
                            r[2][1] - r[0][1],
                            r[1][0] - r[0][0],
                            l.confidence,
                            r,
                            l.text
                        );
                    }
                    let pt = mask::page_text(&run.text);
                    let chars: Vec<char> = pt.text.chars().collect();
                    for d in &run.detections {
                        let v: String = chars[d.start.0.min(chars.len())..d.end.0.min(chars.len())]
                            .iter()
                            .collect();
                        eprintln!("DET {:?} {:?} {:?}", d.detector, d.label, v);
                    }
                    for (r, src) in run.rects.iter().zip(&run.rect_sources) {
                        eprintln!(
                            "RECT {:.0}x{:.0} at {:.0},{:.0} {src}",
                            r[2] - r[0],
                            r[3] - r[1],
                            r[0],
                            r[1]
                        );
                    }
                }
                // 측정용 검출 시간은 처리 시간이 아님
                let secs = (t.elapsed().as_secs_f64() - probe).max(0.0);
                stats.page_secs.push(secs);
                stats.pages += 1;
                doc_secs += secs;
                score_page(&label, i as u32, &run, &pipe.pack, stats);
                layout_stats.pages += 1;
                score_page(&label, i as u32, &run, &pipe.pack, layout_stats);
                let ts = Instant::now();
                if let Some(rec) = recorder.as_mut() {
                    let stem = file.rsplit_once('.').map_or(file, |x| x.0);
                    rec.save_page(
                        &label,
                        i as u32,
                        &run,
                        &pipe.pack,
                        stem,
                        test_pages::Orig::SetFile(file),
                    )?;
                }
                times.0[PageTimes::SAVE] = ts.elapsed().as_secs_f64();
                if o.stage_timing {
                    stats.push_times(&times);
                }
            }
        }
        stats.doc_secs.push(doc_secs);
        if let Some(rec) = recorder.as_mut() {
            rec.doc_done();
        }
        if (n + 1) % 10 == 0 {
            eprintln!("{}건 ({:.0}초)", n + 1, t_all.elapsed().as_secs_f64());
        }
    }
    let mut conditions = BTreeMap::new();
    conditions.insert(
        "ocr".into(),
        "oar-ocr 0.11.2, PP-OCRv5 server_det + 한국어 rec (monkt/paddleocr-onnx), CPU".into(),
    );
    conditions.insert("ocr_options".into(), o.ocr.describe());
    if o.stage_timing {
        conditions.insert(
        "단계 시간".into(),
        "OCR 검출 = 같은 설정의 검출만 한 번 더 돌려 잰 시간(쪽당 시간에서 뺌), OCR 인식 = OCR 한 번 − 검출. 저장은 쪽당 시간에 넣지 않음 (D0는 결과 PDF 만들기 포함)".into(),
    );
    }
    conditions.insert("ner".into(), "KoELECTRA INT8 ONNX, CPU 4스레드".into());
    conditions.insert("pack".into(), pipe.pack.id());
    conditions.insert(
        "slm".into(),
        o.slm_url
            .as_deref()
            .map_or("끔".into(), |u| format!("llama-server {u} (Qwen3.5-4B Q4_K_M, Vulkan, 프롬프트 캐시 켬: 시스템 프롬프트 공통·문서 본문 매번 다름)")),
    );
    if let (true, Some(u)) = (o.vlm_read, &o.vl_url) {
        let model = match o.vl_prompt.as_deref() {
            Some("qwen") => "Qwen3.5-4B Q4_K_M + mmproj F16, 줄 읽기 프롬프트",
            _ => "PaddleOCR-VL-1.6 GGUF, `OCR:`",
        };
        let target = if o.vlm_read_below > 0.0 {
            format!("OCR 신뢰도 {} 미만 줄만", o.vlm_read_below)
        } else {
            "OCR 검출 줄마다".to_string()
        };
        conditions.insert(
            "vlm_read".into(),
            format!(
                "VLM 줄 읽기 (비교 D): {model} llama-server {u} (Vulkan) — {target} VLM 글로 바꿈, 글자 박스는 OCR 글과 정렬해 물려받음, 출력이 비었거나 2배+10자 넘으면 OCR 글 유지. D0 PDF 텍스트는 그대로"
            ),
        );
    } else if let Some(u) = &o.vl_url {
        let model = match o.vl_prompt.as_deref() {
            Some("qwen") => "Qwen3.5-4B Q4_K_M + mmproj F16, 줄 읽기 프롬프트",
            _ => "PaddleOCR-VL-1.6 GGUF, `OCR:`",
        };
        conditions.insert(
            "vl".into(),
            format!(
                "{model} llama-server {u} (Vulkan), 팩 [vl] {:?} — 탐지 더하기만, 줄 단위",
                pipe.pack.vl
            ),
        );
    }
    if o.slm_fix {
        conditions.insert(
            "slm_fix".into(),
            format!(
                "OCR 오인식 보정 탐지 (비교 C1): {:?} — 줄에 찍힌 그대로의 span을 OCR 글자 박스로, 더하기만",
                eval::FixOptions::DEFAULT
            ),
        );
    }
    if o.vlm_direct {
        conditions.insert(
            "vlm_direct".into(),
            format!(
                "VLM 직접 추출 (비교 B): Qwen3.5-4B Q4_K_M + mmproj F16, {:?} — OCR·규칙·NER·서명란·필드·잉크 끔",
                eval::VlmOptions::DEFAULT
            ),
        );
    }
    conditions.insert(
        "처리".into(),
        "문서·쪽 순차 처리, 파일 저장·채점 시간 제외 (D0는 결과 PDF 생성 포함)".into(),
    );
    let out = Output {
        set: o.set.display().to_string(),
        conditions,
        model_load_secs,
        peak_working_set_mb_self: peak_mb(std::process::id()),
        peak_working_set_mb_llama_server: o
            .slm_url
            .as_deref()
            .and_then(server_pid)
            .and_then(peak_mb),
        peak_working_set_mb_vl_server: o.vl_url.as_deref().and_then(server_pid).and_then(peak_mb),
        by_difficulty: by,
        by_layout,
    };
    if let Some(d) = o.out.parent() {
        fs::create_dir_all(d)?;
    }
    fs::write(&o.out, serde_json::to_vec_pretty(&out)?)?;
    // 구성 변화는 지표 키(e5.*)를 바꾸지 않고 변경 사항에 남긴다 (이슈 추적이 끊기지 않게)
    let note = if o.slm_section {
        format!("{} [SLM: 특약 구역 전체]", o.note)
    } else {
        o.note.clone()
    };
    let run_id = crate::eval_cmd::save_image(
        "e5",
        &o.set,
        &note,
        &out.by_difficulty,
        None,
        &pipe.pack.id(),
    )?;
    if let (Some(rec), Some(d)) = (recorder, &o.masked_out) {
        rec.finish(run_id)?;
        println!(
            "테스트 결과 기록: {} (화면에 올리려면 python -I results/aihub_survey/data_manager/build_test_index.py data)",
            d.display()
        );
    }
    for (d, s) in &out.by_difficulty {
        let mean = |v: &Vec<f64>| v.iter().sum::<f64>() / v.len().max(1) as f64;
        let base = s.leak_base();
        let all = s
            .leak_all()
            .map_or(String::new(), |r| format!(" (SALARY 포함 {}/{})", r.k, r.n));
        println!(
            "{d}: 문서 {} 쪽 {} | 유출 기존 범위 {}/{}{all} | PII 값 인식 {}/{} | 서명란 {}/{} (사업주 과잉 {}/{}) | 오탐 {}/{} | 쪽당 {:.2}초 문서당 {:.2}초",
            s.docs,
            s.pages,
            base.k,
            base.n,
            s.value_in_text,
            s.spans,
            s.sign_covered,
            s.sign_boxes,
            s.employer_sign_masked,
            s.employer_sign_boxes,
            s.negatives_masked,
            s.negatives,
            mean(&s.page_secs),
            mean(&s.doc_secs)
        );
        if let Some(c) = s.cer_rate() {
            let hand = if s.cer_hand.1 > 0 {
                format!(
                    " (손글씨 {:.1}% {}/{})",
                    100.0 * s.cer_hand.0 as f64 / s.cer_hand.1 as f64,
                    s.cer_hand.0,
                    s.cer_hand.1
                )
            } else {
                String::new()
            };
            println!(
                "    PII 값 CER {:.1}% (편집 {}/정답 글자 {}){hand}",
                c * 100.0,
                s.cer.0,
                s.cer.1
            );
        }
        if !s.failures.is_empty() {
            println!("    실패: {:?}", s.failures);
        }
    }
    let (tried, done) = engine.reread_counts();
    if tried > 0 {
        let wins = engine.reread_wins();
        let w: Vec<String> = ocr::prep::REREAD_VARIANT_NAMES
            .iter()
            .zip(wins)
            .map(|(n, c)| format!("{n} {c}"))
            .collect();
        println!(
            "저신뢰 줄 재인식: {tried}줄 시도, {done}줄 바꿈 (채택 변형: {})",
            w.join(", ")
        );
    }
    // 단계별 쪽당 시간 (평균 / p95 초, --stage-timing)
    let ds: Vec<&String> = if o.stage_timing {
        out.by_difficulty.keys().collect()
    } else {
        Vec::new()
    };
    if !ds.is_empty() {
        println!(
            "| 단계 | {} |",
            ds.iter()
                .map(|d| format!("{d} 평균 / p95"))
                .collect::<Vec<_>>()
                .join(" | ")
        );
        println!("|---|{}", "---|".repeat(ds.len()));
    }
    for st in STAGES.iter().filter(|_| !ds.is_empty()) {
        let cells: Vec<String> = ds
            .iter()
            .map(|d| {
                out.by_difficulty[*d]
                    .stage_secs
                    .get(*st)
                    .map_or("-".into(), |v| {
                        let m = eval::image::mean_p95(v);
                        format!("{:.2} / {:.2}", m[0], m[1])
                    })
            })
            .collect();
        println!("| {st} | {} |", cells.join(" | "));
    }
    println!(
        "모델 로딩 {:.1}초, 최대 메모리 앱 {:.0}MB / SLM llama-server {:.0}MB / VL llama-server {:.0}MB",
        out.model_load_secs,
        out.peak_working_set_mb_self.unwrap_or(f64::NAN),
        out.peak_working_set_mb_llama_server.unwrap_or(f64::NAN),
        out.peak_working_set_mb_vl_server.unwrap_or(f64::NAN)
    );
    if o.vlm_read {
        let (calls, changed, kept, secs, skipped) =
            out.by_difficulty.values().fold((0, 0, 0, 0.0, 0), |a, s| {
                (
                    a.0 + s.vread_calls,
                    a.1 + s.vread_changed,
                    a.2 + s.vread_kept,
                    a.3 + s.vread_secs,
                    a.4 + s.vread_skipped,
                )
            });
        let pages: usize = out.by_difficulty.values().map(|s| s.pages).sum();
        println!(
            "VLM 줄 읽기: {calls}줄 중 {changed}줄 글 바뀜, {kept}줄 출력 비정상(OCR 글 유지), 신뢰도 높아 안 보냄 {skipped}줄, {secs:.1}초 (쪽당 {:.2}초)",
            secs / pages.max(1) as f64
        );
    } else if o.vl_url.is_some() {
        let (calls, pages, secs) = out.by_difficulty.values().fold((0, 0, 0.0), |a, s| {
            (a.0 + s.vl_calls, a.1 + s.pages, a.2 + s.vl_secs)
        });
        println!(
            "VL 줄 재읽기: {calls}회 (쪽당 {:.2}회), {secs:.1}초 (쪽당 {:.2}초)",
            calls as f64 / pages.max(1) as f64,
            secs / pages.max(1) as f64
        );
    }
    Ok(())
}
