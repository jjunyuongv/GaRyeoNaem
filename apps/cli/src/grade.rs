//! `pii-mask grade` — 사람이 채점하는 화면 (127.0.0.1).
//!
//! `run-images --masked-out`·`mask-files`가 만든 결과 폴더(`test_run.json`이 있는 폴더)를 읽어 원본과 가린 그림을
//! 나란히 보여 주고, 사람이 드래그로 표시한 틀린 곳을 그 폴더의 `grade_marks.json`에 저장한다.
//! - 모델을 올리지 않는다. 그림과 기록 파일만 읽는다.
//! - 127.0.0.1에서만 연다. 로그에는 값·파일 이름을 남기지 않는다.
//! - 표시가 하나라도 저장된 쪽은 "확인한 쪽"이다. 표시 없이 저장하면 "문제 없음"이다.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::{Context, Result};
use axum::extract::{Path as UrlPath, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

pub struct Options {
    /// 결과 폴더들이 든 폴더 (보통 `data`)
    pub data: PathBuf,
    pub port: u16,
    pub open: bool,
}

const INDEX: &str = include_str!("web/grade.html");
const RUN_FILE: &str = "test_run.json";
const PAGES_FILE: &str = "test_pages.jsonl";
const MARKS_FILE: &str = "grade_marks.json";
/// 표시 종류: 못 가림 / 가리면 안 되는 곳을 가림 / 너무 넓게 가림
const KINDS: [&str; 3] = ["miss", "wrong", "wide"];
/// 쪽 하나에 저장하는 표시 수 상한
const MAX_BOXES: usize = 300;
const NO_FORM: &str = "미분류";

/// `test_run.json`에서 화면에 쓰는 항목
#[derive(Deserialize, Serialize, Clone, Default)]
#[serde(default)]
struct RunInfo {
    state: String,
    started: String,
    set: String,
    pack: String,
    note: String,
    slm: bool,
    pages: usize,
}

/// `test_pages.jsonl` 한 줄에서 화면에 쓰는 항목
#[derive(Deserialize)]
struct PageIn {
    doc: String,
    page: u32,
    width: u32,
    height: u32,
    orig: String,
    orig_in_set: bool,
    masked: String,
    #[serde(default)]
    form: Option<String>,
    #[serde(default)]
    rects: Vec<[i32; 4]>,
    #[serde(default)]
    rect_sources: Vec<String>,
}

#[derive(Serialize)]
struct PageOut<'a> {
    doc: &'a str,
    page: u32,
    width: u32,
    height: u32,
    form: &'a str,
    rects: &'a [[i32; 4]],
    sources: &'a [String],
}

struct Page {
    row: PageIn,
    form: String,
}

struct Loaded {
    info: RunInfo,
    pages: Vec<Page>,
}

#[derive(Serialize, Deserialize, Clone)]
struct MarkBox {
    /// [x0, y0, x1, y1] — 쪽 그림 픽셀
    r: [f32; 4],
    kind: String,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct PageMarks {
    boxes: Vec<MarkBox>,
    /// 저장한 시각 (한국 시간)
    at: String,
}

/// `grade_marks.json`
#[derive(Serialize, Deserialize, Default)]
struct Marks {
    version: u32,
    /// `문서#쪽` → 표시
    pages: BTreeMap<String, PageMarks>,
}

fn page_key(doc: &str, page: u32) -> String {
    format!("{doc}#{page}")
}

/// 폴더 이름 하나인가 (경로 구분자·`..` 없음)
fn plain_name(s: &str) -> bool {
    let mut c = Path::new(s).components();
    matches!((c.next(), c.next()), (Some(Component::Normal(_)), None))
        && !s.contains(['/', '\\', ':'])
}

/// 폴더 안쪽만 가리키는 상대 경로인가
fn inside(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains(':')
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

fn load_marks(run_dir: &Path) -> Marks {
    fs::read(run_dir.join(MARKS_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// 임시 파일에 쓰고 이름을 바꾼다 — 쓰다가 멈춰도 앞 기록이 남게
fn save_marks(run_dir: &Path, marks: &Marks) -> Result<()> {
    let tmp = run_dir.join(format!("{MARKS_FILE}.tmp"));
    fs::write(&tmp, serde_json::to_vec_pretty(marks)?)?;
    fs::rename(&tmp, run_dir.join(MARKS_FILE))?;
    Ok(())
}

/// 세트 `manifest.jsonl`의 문서 → 양식 (없으면 빈 표)
fn manifest_forms(set_dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(text) = fs::read_to_string(set_dir.join("manifest.jsonl")) else {
        return out;
    };
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let (Some(d), Some(f)) = (v["doc_id"].as_str(), v["form"].as_str()) {
            out.insert(d.to_string(), f.to_string());
        }
    }
    out
}

fn load_run(run_dir: &Path) -> Result<Loaded> {
    let info: RunInfo = serde_json::from_slice(&fs::read(run_dir.join(RUN_FILE))?)?;
    let text = fs::read_to_string(run_dir.join(PAGES_FILE)).unwrap_or_default();
    let forms = manifest_forms(Path::new(&info.set));
    let mut pages = Vec::new();
    for line in text.lines() {
        // 실행 중이면 마지막 줄이 덜 쓰였을 수 있다 — 읽히는 줄만 쓴다
        let Ok(row) = serde_json::from_str::<PageIn>(line) else {
            continue;
        };
        let form = row
            .form
            .clone()
            .or_else(|| forms.get(&row.doc).cloned())
            .unwrap_or_else(|| NO_FORM.to_string());
        pages.push(Page { row, form });
    }
    Ok(Loaded { info, pages })
}

/// (쪽 기록 파일을 고친 시각, 읽은 내용)
type Cached = (Option<SystemTime>, Arc<Loaded>);

struct App {
    data: PathBuf,
    /// 실행 폴더 이름 → 읽어 둔 실행
    cache: Mutex<BTreeMap<String, Cached>>,
    /// `grade_marks.json`을 읽고 고쳐 쓰는 동안 잡는다
    write: Mutex<()>,
}

impl App {
    fn run_dir(&self, key: &str) -> Option<PathBuf> {
        let dir = self.data.join(key);
        (plain_name(key) && dir.join(RUN_FILE).is_file()).then_some(dir)
    }

    /// 쪽 기록이 바뀌었으면 다시 읽는다 (실행 중인 결과도 새로 고치면 따라온다)
    fn loaded(&self, key: &str) -> Option<(PathBuf, Arc<Loaded>)> {
        let dir = self.run_dir(key)?;
        let stamp = fs::metadata(dir.join(PAGES_FILE))
            .and_then(|m| m.modified())
            .ok();
        let mut cache = self.cache.lock().ok()?;
        if let Some((s, l)) = cache.get(key)
            && *s == stamp
        {
            return Some((dir, l.clone()));
        }
        let l = Arc::new(load_run(&dir).ok()?);
        cache.insert(key.to_string(), (stamp, l.clone()));
        Some((dir, l))
    }
}

type St = State<Arc<App>>;

fn err(code: StatusCode, msg: &str) -> Response {
    (code, msg.to_string()).into_response()
}

fn not_found() -> Response {
    err(StatusCode::NOT_FOUND, "실행을 찾지 못했습니다")
}

async fn index() -> impl IntoResponse {
    Html(INDEX)
}

#[derive(Serialize)]
struct RunRow {
    key: String,
    #[serde(flatten)]
    info: RunInfo,
    /// 확인한 쪽 수
    checked: usize,
    /// 표시가 있는 쪽 수
    flagged: usize,
}

/// 결과 폴더 목록 (최근에 돌린 것부터)
async fn runs(State(app): St) -> Response {
    let mut out: Vec<RunRow> = Vec::new();
    let Ok(entries) = fs::read_dir(&app.data) else {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "data 폴더를 읽지 못했습니다",
        );
    };
    for e in entries.flatten() {
        let dir = e.path();
        let Some(key) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(bytes) = fs::read(dir.join(RUN_FILE)) else {
            continue;
        };
        let Ok(info) = serde_json::from_slice::<RunInfo>(&bytes) else {
            continue;
        };
        let marks = load_marks(&dir);
        out.push(RunRow {
            key: key.to_string(),
            info,
            checked: marks.pages.len(),
            flagged: marks.pages.values().filter(|p| !p.boxes.is_empty()).count(),
        });
    }
    out.sort_by(|a, b| b.info.started.cmp(&a.info.started).then(a.key.cmp(&b.key)));
    Json(out).into_response()
}

#[derive(Serialize)]
struct RunOut<'a> {
    key: &'a str,
    info: &'a RunInfo,
    pages: Vec<PageOut<'a>>,
    marks: BTreeMap<String, PageMarks>,
}

async fn run_detail(State(app): St, UrlPath(key): UrlPath<String>) -> Response {
    let Some((dir, l)) = app.loaded(&key) else {
        return not_found();
    };
    let out = RunOut {
        key: &key,
        info: &l.info,
        pages: l
            .pages
            .iter()
            .map(|p| PageOut {
                doc: &p.row.doc,
                page: p.row.page,
                width: p.row.width,
                height: p.row.height,
                form: &p.form,
                rects: &p.row.rects,
                sources: &p.row.rect_sources,
            })
            .collect(),
        marks: load_marks(&dir).pages,
    };
    Json(out).into_response()
}

/// 쪽 그림: `which` = orig(원본) / masked(가린 결과)
async fn image(
    State(app): St,
    UrlPath((key, n, which)): UrlPath<(String, usize, String)>,
) -> Response {
    let Some((dir, l)) = app.loaded(&key) else {
        return not_found();
    };
    let Some(p) = l.pages.get(n) else {
        return err(StatusCode::NOT_FOUND, "쪽이 없습니다");
    };
    let (base, rel) = match which.as_str() {
        "masked" => (dir, &p.row.masked),
        "orig" if p.row.orig_in_set => (PathBuf::from(&l.info.set), &p.row.orig),
        "orig" => (dir, &p.row.orig),
        _ => return err(StatusCode::NOT_FOUND, "orig 또는 masked"),
    };
    if !inside(rel) {
        return err(StatusCode::BAD_REQUEST, "그림 경로가 올바르지 않습니다");
    }
    let Ok(bytes) = fs::read(base.join(rel)) else {
        return err(StatusCode::NOT_FOUND, "그림 파일이 없습니다");
    };
    let mime = if rel.to_ascii_lowercase().ends_with(".png") {
        "image/png"
    } else {
        "image/jpeg"
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        bytes,
    )
        .into_response()
}

#[derive(Deserialize)]
struct SaveReq {
    /// 쪽 번호 (`pages` 배열의 자리, 0부터)
    n: usize,
    /// 표시 목록. 빈 목록 = 문제 없음, 없으면(null) 확인한 기록을 지운다
    boxes: Option<Vec<MarkBox>>,
}

/// 받은 표시를 쪽 크기 안으로 맞추고, 종류가 틀렸거나 넓이가 없는 것은 버린다
fn clean_boxes(boxes: Vec<MarkBox>, width: u32, height: u32) -> Vec<MarkBox> {
    let (w, h) = (width as f32, height as f32);
    boxes
        .into_iter()
        .filter(|b| KINDS.contains(&b.kind.as_str()) && b.r.iter().all(|v| v.is_finite()))
        .filter_map(|b| {
            let [x0, y0, x1, y1] = b.r;
            let r = [
                x0.min(x1).clamp(0.0, w).round(),
                y0.min(y1).clamp(0.0, h).round(),
                x0.max(x1).clamp(0.0, w).round(),
                y0.max(y1).clamp(0.0, h).round(),
            ];
            (r[2] - r[0] >= 2.0 && r[3] - r[1] >= 2.0).then_some(MarkBox { r, kind: b.kind })
        })
        .take(MAX_BOXES)
        .collect()
}

async fn save(State(app): St, UrlPath(key): UrlPath<String>, Json(req): Json<SaveReq>) -> Response {
    let Some((dir, l)) = app.loaded(&key) else {
        return not_found();
    };
    let Some(p) = l.pages.get(req.n) else {
        return err(StatusCode::NOT_FOUND, "쪽이 없습니다");
    };
    let Ok(_guard) = app.write.lock() else {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "저장 실패");
    };
    let mut marks = load_marks(&dir);
    marks.version = 1;
    let k = page_key(&p.row.doc, p.row.page);
    let saved = match req.boxes {
        Some(boxes) => {
            let (date, time) = eval::runlog::now_kst();
            let pm = PageMarks {
                boxes: clean_boxes(boxes, p.row.width, p.row.height),
                at: format!("{date} {time}"),
            };
            marks.pages.insert(k, pm.clone());
            Some(pm)
        }
        None => {
            marks.pages.remove(&k);
            None
        }
    };
    if save_marks(&dir, &marks).is_err() {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "grade_marks.json을 쓰지 못했습니다",
        );
    }
    Json(saved).into_response()
}

pub fn run(o: &Options) -> Result<()> {
    if !o.data.is_dir() {
        anyhow::bail!("폴더가 없습니다: {}", o.data.display());
    }
    let app = Arc::new(App {
        data: o.data.clone(),
        cache: Mutex::new(BTreeMap::new()),
        write: Mutex::new(()),
    });
    let router = Router::new()
        .route("/", get(index))
        .route("/api/runs", get(runs))
        .route("/api/runs/{key}", get(run_detail))
        .route("/api/runs/{key}/marks", post(save))
        .route("/api/runs/{key}/pages/{n}/{which}", get(image))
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
        eprintln!("채점 화면: {url}  (끄려면 Ctrl+C)");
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
    fn names_and_paths_stay_inside() {
        assert!(plain_name("test_sample_v2"));
        assert!(!plain_name(".."));
        assert!(!plain_name("a/b"));
        assert!(!plain_name("a\\b"));
        assert!(!plain_name("C:"));
        assert!(!plain_name(""));
        assert!(inside("이력서/a_p1.jpg"));
        assert!(!inside("../a.jpg"));
        assert!(!inside("/a.jpg"));
        assert!(!inside("C:/a.jpg"));
    }

    #[test]
    fn boxes_are_cleaned() {
        let b = |r, kind: &str| MarkBox {
            r,
            kind: kind.to_string(),
        };
        let got = clean_boxes(
            vec![
                b([50.0, 40.0, 10.0, 20.0], "miss"),
                b([-5.0, 0.0, 300.0, 30.0], "wide"),
                b([10.0, 10.0, 10.5, 40.0], "wrong"),
                b([10.0, 10.0, 40.0, 40.0], "other"),
                b([f32::NAN, 10.0, 40.0, 40.0], "miss"),
            ],
            200,
            100,
        );
        let rs: Vec<[f32; 4]> = got.iter().map(|x| x.r).collect();
        assert_eq!(rs, vec![[10.0, 20.0, 50.0, 40.0], [0.0, 0.0, 200.0, 30.0]]);
    }

    #[test]
    fn marks_round_trip_and_forms_resolve() {
        let dir = std::env::temp_dir().join(format!("pii_grade_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let set = dir.join("set");
        let run = dir.join("run");
        fs::create_dir_all(&set).unwrap();
        fs::create_dir_all(&run).unwrap();
        fs::write(
            set.join("manifest.jsonl"),
            r#"{"doc_id":"d1","form":"근로계약서"}"#,
        )
        .unwrap();
        let info =
            serde_json::json!({"state": "done", "set": set.display().to_string(), "pages": 3});
        fs::write(run.join(RUN_FILE), info.to_string()).unwrap();
        let row = |doc: &str, form: &str| {
            format!(
                r#"{{"doc":"{doc}","page":1,"width":10,"height":10,"orig":"a.jpg","orig_in_set":true,"masked":"a.jpg"{form}}}"#
            )
        };
        fs::write(
            run.join(PAGES_FILE),
            format!(
                "{}\n{}\n{}\n{{\"doc\":",
                row("d1", ""),
                row("d2", r#","form":"이력서""#),
                row("d3", "")
            ),
        )
        .unwrap();
        let l = load_run(&run).unwrap();
        let forms: Vec<&str> = l.pages.iter().map(|p| p.form.as_str()).collect();
        assert_eq!(forms, vec!["근로계약서", "이력서", NO_FORM]);

        let mut m = load_marks(&run);
        assert!(m.pages.is_empty());
        m.pages.insert(page_key("d1", 1), PageMarks::default());
        save_marks(&run, &m).unwrap();
        assert!(load_marks(&run).pages.contains_key("d1#1"));
        let _ = fs::remove_dir_all(&dir);
    }
}
