//! `pii-mask serve` — 로컬 웹 화면.
//!
//! 문서(PDF·PNG·JPG)를 올리면 기본 개인정보를 가리고, 미리보기에서 종류를 켜고 끄거나 직접 가릴 글을 더한 뒤
//! PDF(래스터만 — 텍스트 레이어 없음)·PNG로 내려받는다.
//! - 127.0.0.1에서만 연다. 올린 문서·결과는 메모리에만 두고(최근 [`KEEP_DOCS`]건) 디스크·로그에 쓰지 않는다.
//!   로그에는 건수·시간만 남긴다 (값·파일 이름 없음).
//! - 무거운 처리(OCR·VLM 읽기·탐지·마스킹)는 작업 스레드 하나가 순서대로 맡는다. 탐지(정책 적용 전)는 문서를
//!   올릴 때 한 번만 하고, 종류·입력 글이 바뀌면 정책 적용과 마스킹 단계만 다시 돈다.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use anyhow::{Context, Result};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use eval::Pipeline;
use eval::image::{DiffStats, find_term, mask_page, vlm_read_page};
use image::RgbImage;
use ocr::OcrPage;
use pdfium_render::prelude::Pdfium;
use pii_core::{Detection, Label};
use rulepack::PolicyDef;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

pub struct Options {
    pub port: u16,
    pub pack: PathBuf,
    /// SLM llama-server (없거나 응답 없으면 규칙·NER만)
    pub slm_url: Option<String>,
    /// VLM 줄 읽기 llama-server (PaddleOCR-VL). 없거나 응답 없으면 OCR 글 그대로
    pub vl_url: Option<String>,
    /// VLM 줄 읽기 대상 OCR 신뢰도 기준 (0 = 모든 줄)
    pub vlm_read_below: f32,
    /// 민감정보 다섯 종류를 켜거나 끔 (없으면 팩 정책대로). 화면의 처음 설정이 된다
    pub sensitive: Option<bool>,
    pub ocr: ocr::OcrOptions,
    /// 시작하면 기본 브라우저로 열기
    pub open: bool,
}

const INDEX: &str = include_str!("web/index.html");
/// 메모리에 두는 최근 문서 수 (넘으면 오래된 것부터 지움)
const KEEP_DOCS: usize = 4;
/// PDF 래스터 해상도 (run-images와 같음)
const PDF_DPI: f32 = 200.0;
/// PDF 쪽 텍스트 레이어 글자(공백 제외)가 이보다 적으면 스캔 쪽으로 보고 OCR
const MIN_TEXT_LAYER_CHARS: usize = 20;
/// 입력 글: 개수·길이 상한, 공백 뺀 최소 글자 수 (한 글자는 문서 곳곳을 가려 막음)
const MAX_TERMS: usize = 50;
const MAX_TERM_CHARS: usize = 100;
const MIN_TERM_CHARS: usize = 2;

/// 화면의 종류 목록 (라벨, 이름). 고유식별정보(`Label::ALWAYS_MASKED`)는 잠금으로 표시
const LABELS: [(Label, &str); 18] = [
    (Label::Rrn, "주민등록번호"),
    (Label::Frn, "외국인등록번호"),
    (Label::Passport, "여권번호"),
    (Label::DriverLicense, "운전면허번호"),
    (Label::Name, "이름"),
    (Label::Address, "주소"),
    (Label::Phone, "전화번호"),
    (Label::Email, "이메일"),
    (Label::Account, "계좌번호"),
    (Label::BirthDate, "생년월일"),
    (Label::EmpId, "사번"),
    (Label::Health, "건강 정보"),
    (Label::Union, "노동조합 가입"),
    (Label::Criminal, "범죄 경력"),
    (Label::Religion, "종교"),
    (Label::Political, "정치 성향"),
    (Label::Salary, "급여"),
    (Label::BizNo, "사업자등록번호"),
];

/// 가림 설정 (화면 ↔ 서버)
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Settings {
    /// 가리지 않을 라벨 (고유식별정보는 넣어도 무시)
    off: Vec<Label>,
    /// 근로자·보호자 서명란
    sign_worker: bool,
    /// 사업주 서명란
    sign_employer: bool,
    /// 직접 가릴 글
    terms: Vec<String>,
}

#[derive(Clone, Serialize)]
struct LabelInfo {
    key: Label,
    name: &'static str,
    always: bool,
}

#[derive(Clone, Serialize)]
struct Info {
    slm: bool,
    vlm_read: bool,
    vlm_read_below: f32,
    labels: Vec<LabelInfo>,
    defaults: Settings,
    min_term_chars: usize,
}

#[derive(Clone, Serialize)]
struct RectOut {
    r: [f32; 4],
    /// 라벨 키(NAME 등) / SIGNATURE / TERM:번호 / FILL / OTHER
    kind: String,
}

#[derive(Clone, Serialize)]
struct PageMeta {
    width: u32,
    height: u32,
    /// "텍스트 레이어" / "OCR"
    source: &'static str,
    rects: Vec<RectOut>,
}

#[derive(Clone)]
struct PagePng {
    orig: Arc<Vec<u8>>,
    masked: Arc<Vec<u8>>,
}

/// 화면에 보내는 문서 상태
#[derive(Clone, Serialize)]
struct DocView {
    id: u64,
    /// processing / done / error
    state: &'static str,
    done: usize,
    total: usize,
    error: Option<String>,
    /// 결과가 바뀔 때마다 1씩 (미리보기 캐시 무효화)
    rev: u64,
    settings: Option<Settings>,
    pages: Vec<PageMeta>,
    /// 입력 글마다 찾은 곳 수 (settings.terms 순서)
    term_hits: Vec<usize>,
    /// 라벨별 탐지 수 (정책 적용 전 — 꺼 둔 종류도 몇 곳 있는지 보이게)
    found: BTreeMap<String, usize>,
    /// 처리 시간(초)
    secs: f64,
    /// 알림 (SLM·VLM 실패로 대체한 경우 등 — 값 없음)
    notes: Vec<String>,
    #[serde(skip)]
    png: Vec<PagePng>,
}

impl DocView {
    fn new(id: u64) -> Self {
        DocView {
            id,
            state: "processing",
            done: 0,
            total: 0,
            error: None,
            rev: 0,
            settings: None,
            pages: Vec::new(),
            term_hits: Vec::new(),
            found: BTreeMap::new(),
            secs: 0.0,
            notes: Vec::new(),
            png: Vec::new(),
        }
    }
}

#[derive(Default)]
struct Shared {
    docs: Mutex<BTreeMap<u64, DocView>>,
    next: AtomicU64,
}

impl Shared {
    fn update(&self, id: u64, f: impl FnOnce(&mut DocView)) {
        if let Ok(mut docs) = self.docs.lock()
            && let Some(d) = docs.get_mut(&id)
        {
            f(d);
        }
    }

    fn get(&self, id: u64) -> Option<DocView> {
        self.docs.lock().ok()?.get(&id).cloned()
    }
}

enum Job {
    Process {
        id: u64,
        bytes: Vec<u8>,
    },
    Remask {
        id: u64,
        settings: Settings,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Pdf {
        id: u64,
        reply: oneshot::Sender<Result<Vec<u8>, String>>,
    },
    Drop {
        id: u64,
    },
}

struct PageWork {
    image: RgbImage,
    text: OcrPage,
    page_text: String,
    /// 정책 적용 전 탐지
    raw: Vec<Detection>,
    /// SLM을 이미 불렀는가 (민감정보를 끈 채 올린 문서는 나중에 켤 때 부른다)
    slm_tried: bool,
    masked: Option<RgbImage>,
}

struct DocWork {
    pages: Vec<PageWork>,
    dpi: f32,
}

struct Worker {
    pipe: Pipeline,
    engine: ocr::OcrEngine,
    pdfium: Pdfium,
    base_policy: PolicyDef,
    defaults: Settings,
    docs: BTreeMap<u64, DocWork>,
    shared: Arc<Shared>,
}

/// 마스크 사각형 출처 → 화면 종류 키
fn rect_kind(src: &str) -> String {
    if let Some(n) = src.strip_prefix("입력 ") {
        return format!("TERM:{n}");
    }
    match src {
        "서명란" => "SIGNATURE".into(),
        "줄 메움" => "FILL".into(),
        _ => src
            .split(|c: char| c.is_whitespace() || c == '/')
            .find(|t| t.len() >= 2 && t.chars().all(|c| c.is_ascii_uppercase() || c == '_'))
            .unwrap_or("OTHER")
            .to_string(),
    }
}

fn png(img: &RgbImage) -> Result<Vec<u8>, String> {
    let mut v = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut v), image::ImageFormat::Png)
        .map_err(|_| "PNG 인코딩 실패".to_string())?;
    Ok(v)
}

/// 입력 글 정리: 앞뒤 공백 제거, 너무 짧은 글·중복 제거, 개수·길이 제한
fn clean_terms(terms: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in terms {
        let t: String = t.trim().chars().take(MAX_TERM_CHARS).collect();
        if t.chars().filter(|c| !c.is_whitespace()).count() < MIN_TERM_CHARS || out.contains(&t) {
            continue;
        }
        out.push(t);
        if out.len() >= MAX_TERMS {
            break;
        }
    }
    out
}

/// 설정 → 팩 정책 (고유식별정보는 끌 수 없음, 소속 모르는 서명란은 늘 가림)
fn policy_for(base: &PolicyDef, s: &Settings) -> PolicyDef {
    let mut p = base.clone();
    p.off = s
        .off
        .iter()
        .copied()
        .filter(|l| !Label::ALWAYS_MASKED.contains(l))
        .collect();
    p.signature.insert("worker".into(), s.sign_worker);
    p.signature.insert("guardian".into(), s.sign_worker);
    p.signature.insert("employer".into(), s.sign_employer);
    p.signature.insert("unknown".into(), true);
    p
}

impl Worker {
    fn run(&mut self, rx: mpsc::Receiver<Job>) {
        for job in rx {
            match job {
                Job::Process { id, bytes } => {
                    let t = Instant::now();
                    let r = self
                        .process(id, &bytes)
                        .and_then(|()| self.remask(id, &self.defaults.clone()));
                    let secs = t.elapsed().as_secs_f64();
                    match r {
                        Ok(()) => {
                            let pages = self.docs.get(&id).map_or(0, |d| d.pages.len());
                            eprintln!("문서 {id}: {pages}쪽 처리 {secs:.1}초");
                            self.shared.update(id, |d| {
                                d.state = "done";
                                d.secs = secs;
                            });
                        }
                        Err(e) => {
                            eprintln!("문서 {id}: 처리 실패");
                            self.docs.remove(&id);
                            self.shared.update(id, |d| {
                                d.state = "error";
                                d.error = Some(e);
                            });
                        }
                    }
                }
                Job::Remask {
                    id,
                    settings,
                    reply,
                } => {
                    let r = self.remask(id, &settings);
                    let _ = reply.send(r);
                }
                Job::Pdf { id, reply } => {
                    let r = self
                        .docs
                        .get(&id)
                        .ok_or("문서가 없습니다".to_string())
                        .and_then(|d| {
                            let imgs: Vec<RgbImage> =
                                d.pages.iter().filter_map(|p| p.masked.clone()).collect();
                            mask::image_pdf(&imgs, d.dpi).map_err(|_| "PDF 만들기 실패".to_string())
                        });
                    let _ = reply.send(r);
                }
                Job::Drop { id } => {
                    self.docs.remove(&id);
                }
            }
        }
    }

    /// 읽기 → 쪽마다 글(텍스트 레이어 또는 OCR + VLM 읽기) → 정책 적용 전 탐지
    fn process(&mut self, id: u64, bytes: &[u8]) -> Result<(), String> {
        // 오래된 문서 지우기
        while self.docs.len() >= KEEP_DOCS {
            let Some(&old) = self.docs.keys().next() else {
                break;
            };
            self.docs.remove(&old);
            if let Ok(mut d) = self.shared.docs.lock() {
                d.remove(&old);
            }
        }
        let mut inputs: Vec<(RgbImage, Option<OcrPage>)> = Vec::new();
        let (dpi, ocr_dpi) = if bytes.starts_with(b"%PDF") {
            let pages = mask::read_pdf(&self.pdfium, bytes, PDF_DPI)
                .map_err(|_| "PDF를 읽지 못했습니다 (암호가 걸렸거나 손상된 파일)".to_string())?;
            for p in pages {
                let n: usize = p
                    .text
                    .lines
                    .iter()
                    .map(|l| l.text.chars().filter(|c| !c.is_whitespace()).count())
                    .sum();
                inputs.push((p.image, (n >= MIN_TEXT_LAYER_CHARS).then_some(p.text)));
            }
            (PDF_DPI, Some((PDF_DPI, PDF_DPI)))
        } else {
            let img = image::load_from_memory(bytes)
                .map_err(|_| "PNG·JPG·PDF 파일만 올릴 수 있습니다".to_string())?
                .to_rgb8();
            let fd = ocr::prep::file_dpi(bytes);
            inputs.push((img, None));
            (fd.map_or(200.0, |d| d.0.clamp(72.0, 600.0)), fd)
        };
        if inputs.is_empty() {
            return Err("쪽이 없는 문서입니다".into());
        }
        let total = inputs.len();
        self.shared.update(id, |d| d.total = total);
        let mut stats = DiffStats::default();
        let mut pages = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut found: BTreeMap<String, usize> = BTreeMap::new();
        for (i, (image, layer)) in inputs.into_iter().enumerate() {
            let (text, source) = match layer {
                Some(t) => (t, "텍스트 레이어"),
                None => {
                    let mut t = self
                        .engine
                        .recognize_dpi(image.clone(), ocr_dpi)
                        .map_err(|_| format!("{}쪽 OCR 실패", i + 1))?;
                    if self.pipe.vlm_read.is_some()
                        && vlm_read_page(&self.pipe, &image, &mut t, &mut stats).is_err()
                    {
                        notes.push(format!("{}쪽: VLM 줄 읽기 실패 → OCR 글로 탐지", i + 1));
                    }
                    (t, "OCR")
                }
            };
            let page_text = mask::page_text(&text).text;
            let slm_tried = self.pipe.slm.is_some() && self.pipe.masks_sensitive();
            let raw = match self.pipe.detect_raw(&page_text, eval::TextKind::OcrLines) {
                Ok((r, _)) => r,
                Err(_) if self.pipe.slm.is_some() => {
                    // SLM 서버가 멈췄으면 규칙·NER만으로
                    let slm = self.pipe.slm.take();
                    let r = self.pipe.detect_raw(&page_text, eval::TextKind::OcrLines);
                    self.pipe.slm = slm;
                    notes.push(format!("{}쪽: SLM 호출 실패 → 규칙·NER만으로 탐지", i + 1));
                    r.map_err(|_| format!("{}쪽 탐지 실패", i + 1))?.0
                }
                Err(_) => return Err(format!("{}쪽 탐지 실패", i + 1)),
            };
            for d in &raw {
                *found.entry(eval::label_key(d.label)).or_default() += 1;
            }
            let orig = Arc::new(png(&image)?);
            pages.push(PageWork {
                image,
                text,
                page_text,
                raw,
                slm_tried,
                masked: None,
            });
            self.shared.update(id, |d| {
                d.done = i + 1;
                d.pages.push(PageMeta {
                    width: pages[i].image.width(),
                    height: pages[i].image.height(),
                    source,
                    rects: Vec::new(),
                });
                d.png.push(PagePng {
                    orig: orig.clone(),
                    masked: orig,
                });
            });
        }
        self.docs.insert(id, DocWork { pages, dpi });
        self.shared.update(id, |d| {
            d.notes = notes;
            d.found = found;
        });
        Ok(())
    }

    /// 정책 적용 + 마스킹 단계만 다시 (탐지는 그대로)
    fn remask(&mut self, id: u64, s: &Settings) -> Result<(), String> {
        let Worker {
            pipe,
            docs,
            base_policy,
            shared,
            ..
        } = self;
        let doc = docs.get_mut(&id).ok_or("문서가 없습니다".to_string())?;
        let mut s = s.clone();
        s.terms = clean_terms(&s.terms);
        s.off.retain(|l| !Label::ALWAYS_MASKED.contains(l));
        pipe.pack.policy = policy_for(base_policy, &s);
        // 민감정보를 끈 채 올린 문서에서 나중에 켰으면 이때 SLM을 부른다 (쪽마다 한 번만)
        let mut late_found: BTreeMap<String, usize> = BTreeMap::new();
        let mut late_notes: Vec<String> = Vec::new();
        if pipe.slm.is_some() && pipe.masks_sensitive() {
            for (pi, p) in doc.pages.iter_mut().enumerate().filter(|(_, p)| !p.slm_tried) {
                p.slm_tried = true;
                match pipe.detect_sensitive(&p.page_text) {
                    Ok(found) => {
                        for d in &found {
                            *late_found.entry(eval::label_key(d.label)).or_default() += 1;
                        }
                        p.raw.extend(found);
                    }
                    Err(_) => late_notes.push(format!(
                        "{}쪽: SLM 호출 실패 → 민감정보를 찾지 못했습니다",
                        pi + 1
                    )),
                }
            }
        }
        let mut stats = DiffStats::default();
        let mut metas = Vec::new();
        let mut pngs = Vec::new();
        let mut hits = vec![0usize; s.terms.len()];
        for (pi, p) in doc.pages.iter_mut().enumerate() {
            let dets = pipe.apply_policy(&p.page_text, p.raw.clone());
            let run = mask_page(
                pipe,
                &p.image,
                p.text.clone(),
                dets,
                &eval::DetectTiming::default(),
                &s.terms,
                &mut stats,
            )
            .map_err(|_| format!("{}쪽 마스킹 실패", pi + 1))?;
            for (ti, term) in s.terms.iter().enumerate() {
                hits[ti] += p
                    .text
                    .lines
                    .iter()
                    .map(|l| find_term(&l.text, term).len())
                    .sum::<usize>();
            }
            metas.push(
                run.rects
                    .iter()
                    .zip(&run.rect_sources)
                    .map(|(r, src)| RectOut {
                        r: *r,
                        kind: rect_kind(src),
                    })
                    .collect::<Vec<_>>(),
            );
            pngs.push(Arc::new(png(&run.masked)?));
            p.masked = Some(run.masked);
        }
        // 다음 문서 처리는 기본 정책으로
        pipe.pack.policy = base_policy.clone();
        shared.update(id, |d| {
            for (m, rects) in d.pages.iter_mut().zip(metas) {
                m.rects = rects;
            }
            for (pp, masked) in d.png.iter_mut().zip(pngs) {
                pp.masked = masked;
            }
            d.term_hits = hits;
            for (k, n) in late_found {
                *d.found.entry(k).or_default() += n;
            }
            d.notes.extend(late_notes);
            d.settings = Some(s);
            d.rev += 1;
        });
        Ok(())
    }
}

/// 작업 스레드: 모델을 올리고(결과를 `ready`로 알림) 작업을 순서대로 처리
fn worker_main(
    o: WorkerOpts,
    shared: Arc<Shared>,
    rx: mpsc::Receiver<Job>,
    ready: mpsc::Sender<Result<Info, String>>,
) {
    let built = (|| -> Result<(Worker, Info)> {
        let root = Path::new(".");
        let slm_url = o.slm_url.filter(|u| {
            let ok = eval::server_ready(u);
            if !ok {
                eprintln!("SLM 서버({u}) 응답 없음 → 규칙·NER만으로 탐지합니다");
            }
            ok
        });
        let mut pipe = Pipeline::new(
            &root.join(&o.pack),
            Some(&root.join("models/ner/koelectra-ko-pii-ner")),
            slm_url.as_deref(),
        )?;
        if let Some(slm) = pipe.slm.take() {
            // run-images --slm-section과 같은 구성 (E4b: 특약 구역 전체를 SLM에)
            pipe.slm = Some(slm.with_section("특약"));
        }
        if let Some(on) = o.sensitive {
            pipe.set_sensitive(on);
        }
        if let Some(u) = o.vl_url.as_deref() {
            if eval::server_ready(u) {
                pipe.vlm_read = Some(eval::VlClient::new(u)?);
                pipe.vlm_read_below = o.vlm_read_below;
            } else {
                eprintln!("VLM 서버({u}) 응답 없음 → OCR 글만으로 탐지합니다");
            }
        }
        let models = ocr::OcrModels::in_dir(&root.join("models/ocr/monkt"));
        let engine = ocr::OcrEngine::with_options(&models, o.ocr)?;
        let pdfium = mask::bind_pdfium(root)?;
        let base_policy = pipe.pack.policy.clone();
        let defaults = Settings {
            off: base_policy
                .off
                .iter()
                .copied()
                .filter(|l| !Label::ALWAYS_MASKED.contains(l))
                .collect(),
            sign_worker: pipe.pack.masks_signature("worker"),
            sign_employer: pipe.pack.masks_signature("employer"),
            terms: Vec::new(),
        };
        let info = Info {
            slm: pipe.slm.is_some(),
            vlm_read: pipe.vlm_read.is_some(),
            vlm_read_below: pipe.vlm_read_below,
            labels: LABELS
                .iter()
                .map(|&(key, name)| LabelInfo {
                    key,
                    name,
                    always: Label::ALWAYS_MASKED.contains(&key),
                })
                .collect(),
            defaults: defaults.clone(),
            min_term_chars: MIN_TERM_CHARS,
        };
        Ok((
            Worker {
                pipe,
                engine,
                pdfium,
                base_policy,
                defaults,
                docs: BTreeMap::new(),
                shared,
            },
            info,
        ))
    })();
    match built {
        Ok((mut w, info)) => {
            let _ = ready.send(Ok(info));
            w.run(rx);
        }
        Err(e) => {
            let _ = ready.send(Err(format!("{e:#}")));
        }
    }
}

struct WorkerOpts {
    pack: PathBuf,
    slm_url: Option<String>,
    vl_url: Option<String>,
    vlm_read_below: f32,
    sensitive: Option<bool>,
    ocr: ocr::OcrOptions,
}

struct App {
    shared: Arc<Shared>,
    jobs: mpsc::Sender<Job>,
    info: Info,
}

type St = State<Arc<App>>;

fn err(code: StatusCode, msg: &str) -> Response {
    (code, msg.to_string()).into_response()
}

async fn index() -> impl IntoResponse {
    ([(header::CACHE_CONTROL, "no-store")], Html(INDEX))
}

async fn get_info(State(app): St) -> Response {
    axum::Json(app.info.clone()).into_response()
}

async fn upload(State(app): St, body: Bytes) -> Response {
    if body.is_empty() {
        return err(StatusCode::BAD_REQUEST, "빈 파일입니다");
    }
    let id = app.shared.next.fetch_add(1, Ordering::Relaxed) + 1;
    if let Ok(mut d) = app.shared.docs.lock() {
        d.insert(id, DocView::new(id));
    }
    if app
        .jobs
        .send(Job::Process {
            id,
            bytes: body.to_vec(),
        })
        .is_err()
    {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "작업 스레드가 멈췄습니다",
        );
    }
    axum::Json(serde_json::json!({ "id": id })).into_response()
}

async fn doc(State(app): St, UrlPath(id): UrlPath<u64>) -> Response {
    match app.shared.get(id) {
        Some(d) => axum::Json(d).into_response(),
        None => err(
            StatusCode::NOT_FOUND,
            "문서가 없습니다 (오래되어 지워졌을 수 있음)",
        ),
    }
}

fn png_response(bytes: Arc<Vec<u8>>, download: Option<String>) -> Response {
    let mut r = (
        [
            (header::CONTENT_TYPE, "image/png".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        bytes.as_ref().clone(),
    )
        .into_response();
    if let Some(name) = download
        && let Ok(v) = format!("attachment; filename=\"{name}\"").parse()
    {
        r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    r
}

async fn page_png(
    State(app): St,
    UrlPath((id, n, which)): UrlPath<(u64, usize, String)>,
) -> Response {
    let Some(d) = app.shared.get(id) else {
        return err(StatusCode::NOT_FOUND, "문서가 없습니다");
    };
    let Some(p) = n.checked_sub(1).and_then(|i| d.png.get(i)) else {
        return err(StatusCode::NOT_FOUND, "쪽이 없습니다");
    };
    match which.as_str() {
        "orig.png" => png_response(p.orig.clone(), None),
        "masked.png" => png_response(p.masked.clone(), None),
        "download.png" if d.state == "done" => {
            png_response(p.masked.clone(), Some(format!("masked-{id}-p{n}.png")))
        }
        _ => err(StatusCode::NOT_FOUND, "없는 경로"),
    }
}

async fn remask(
    State(app): St,
    UrlPath(id): UrlPath<u64>,
    axum::Json(settings): axum::Json<Settings>,
) -> Response {
    if app.shared.get(id).is_none_or(|d| d.state != "done") {
        return err(
            StatusCode::CONFLICT,
            "처리가 끝난 문서만 다시 가릴 수 있습니다",
        );
    }
    let (tx, rx) = oneshot::channel();
    if app
        .jobs
        .send(Job::Remask {
            id,
            settings,
            reply: tx,
        })
        .is_err()
    {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "작업 스레드가 멈췄습니다",
        );
    }
    match rx.await {
        Ok(Ok(())) => doc(State(app), UrlPath(id)).await,
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, &e),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "작업 스레드가 멈췄습니다",
        ),
    }
}

async fn pdf(State(app): St, UrlPath(id): UrlPath<u64>) -> Response {
    if app.shared.get(id).is_none_or(|d| d.state != "done") {
        return err(StatusCode::CONFLICT, "처리가 끝난 문서만 받을 수 있습니다");
    }
    let (tx, rx) = oneshot::channel();
    if app.jobs.send(Job::Pdf { id, reply: tx }).is_err() {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "작업 스레드가 멈췄습니다",
        );
    }
    match rx.await {
        Ok(Ok(bytes)) => (
            [
                (header::CONTENT_TYPE, "application/pdf".to_string()),
                (header::CACHE_CONTROL, "no-store".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"masked-{id}.pdf\""),
                ),
            ],
            bytes,
        )
            .into_response(),
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, &e),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "작업 스레드가 멈췄습니다",
        ),
    }
}

async fn delete(State(app): St, UrlPath(id): UrlPath<u64>) -> Response {
    if let Ok(mut d) = app.shared.docs.lock() {
        d.remove(&id);
    }
    let _ = app.jobs.send(Job::Drop { id });
    StatusCode::NO_CONTENT.into_response()
}

pub fn run(o: &Options) -> Result<()> {
    let shared = Arc::new(Shared::default());
    let (job_tx, job_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let wo = WorkerOpts {
        pack: o.pack.clone(),
        slm_url: o.slm_url.clone(),
        vl_url: o.vl_url.clone(),
        vlm_read_below: o.vlm_read_below,
        sensitive: o.sensitive,
        ocr: o.ocr,
    };
    let ws = shared.clone();
    eprintln!("모델을 올리는 중…");
    std::thread::Builder::new()
        .name("pii-mask-worker".into())
        .spawn(move || worker_main(wo, ws, job_rx, ready_tx))
        .context("작업 스레드 시작 실패")?;
    let info = ready_rx
        .recv()
        .context("작업 스레드가 멈췄습니다")?
        .map_err(anyhow::Error::msg)?;
    eprintln!(
        "탐지: 규칙·NER{} / 글 읽기: OCR{}",
        if info.slm { "·SLM" } else { " (SLM 꺼짐)" },
        if info.vlm_read {
            if info.vlm_read_below > 0.0 {
                format!(" + VLM(신뢰도 {} 미만 줄)", info.vlm_read_below)
            } else {
                " + VLM(모든 줄)".to_string()
            }
        } else {
            String::new()
        }
    );
    let app = Arc::new(App {
        shared,
        jobs: job_tx,
        info,
    });
    let router = Router::new()
        .route("/", get(index))
        .route("/api/info", get(get_info))
        .route("/api/docs", post(upload))
        .route("/api/docs/{id}", get(doc).delete(delete))
        .route("/api/docs/{id}/mask", post(remask))
        .route("/api/docs/{id}/download.pdf", get(pdf))
        .route("/api/docs/{id}/pages/{n}/{which}", get(page_png))
        .layer(DefaultBodyLimit::max(64 << 20))
        .with_state(app);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let port = o.port;
    let open = o.open;
    rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .with_context(|| {
                format!("127.0.0.1:{port}를 열지 못했습니다 (이미 쓰는 중이면 --port로 바꾸세요)")
            })?;
        let url = format!("http://127.0.0.1:{port}");
        eprintln!("화면: {url}  (끄려면 Ctrl+C)");
        if open {
            let _ = std::process::Command::new("cmd")
                .args(["/C", "start", "", &url])
                .spawn();
        }
        axum::serve(listener, router).await?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_kinds() {
        assert_eq!(rect_kind("탐지 NAME/Rules"), "NAME");
        assert_eq!(rect_kind("필드 BIRTH_DATE"), "BIRTH_DATE");
        assert_eq!(rect_kind("서명란"), "SIGNATURE");
        assert_eq!(rect_kind("입력 2"), "TERM:2");
        assert_eq!(rect_kind("줄 메움"), "FILL");
        assert_eq!(rect_kind("무엇"), "OTHER");
    }

    #[test]
    fn terms_are_cleaned() {
        let t = clean_terms(&[
            " 가 ".into(),
            "홍길동".into(),
            " 홍길동 ".into(),
            "A B".into(),
        ]);
        assert_eq!(t, vec!["홍길동".to_string(), "A B".to_string()]);
    }

    #[test]
    fn unique_ids_cannot_be_turned_off() {
        let base = PolicyDef {
            off: vec![],
            no_propagate: vec![],
            propagate_need_context: vec![],
            propagate_min_chars: 3,
            propagate_digit_boundary: false,
            no_propagate_ner: false,
            off_patterns: vec![],
            signature: BTreeMap::new(),
        };
        let s = Settings {
            off: vec![Label::Rrn, Label::Salary],
            sign_worker: false,
            sign_employer: false,
            terms: vec![],
        };
        let p = policy_for(&base, &s);
        assert_eq!(p.off, vec![Label::Salary]);
        assert_eq!(p.signature.get("unknown"), Some(&true));
    }
}
