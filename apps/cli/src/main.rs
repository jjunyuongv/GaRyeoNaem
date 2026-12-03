//! `pii-mask` — 근로계약서 개인정보 마스킹 PoC CLI.
//!
//! 각 단계 구현은 PLAN.md 4장 순서대로 채운다. 구현된 것: `forms extract` (1-1), `synth` (5단계), `data-report` (6단계).

mod eval_cmd;
mod eval_text;
mod fill_forms;
mod final_report;
mod forms;
mod grade;
mod mask_files;
mod ocr_diag;
mod report;
mod run_images;
mod serve;
mod synth_cmd;
mod test_pages;

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(name = "pii-mask", version, about = "근로계약서 개인정보 마스킹 PoC")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// 표준근로계약서 양식 처리 (1단계)
    Forms {
        #[command(subcommand)]
        action: FormsAction,
    },
    /// 합성 데이터 생성 (3~5단계)
    Synth(SynthArgs),
    /// 데이터 점검 리포트 (6단계): 라벨 통계·분포·임의 비율
    DataReport(ReportArgs),
    /// 텍스트 세트 탐지 평가 (E1·E2·E4)
    EvalText(EvalTextArgs),
    /// 이미지·PDF 세트 엔드투엔드: OCR → 탐지 → 마스킹 → 채점 (E5)
    RunImages(RunImagesArgs),
    /// OCR 진단 (개발용 세트만): PII 값 박스별 오인식·미검출 사례 잘라 모으기 + 분류 표 + CER
    OcrDiag(OcrDiagArgs),
    /// 13단계 판정 리포트 (results/report.md)
    FinalReport {
        #[arg(long, default_value = "results/report.md")]
        out: PathBuf,
    },
    /// OCR 실행 (8단계)
    Ocr,
    /// 개인정보 탐지: 규칙 팩·NER·SLM (9~11단계)
    Detect,
    /// 마스킹 (12단계)
    Mask,
    /// 개선 기록: 이슈·실행 로그 갱신 (results/runs → docs/issues.md, docs/run_log.md)
    Eval {
        #[command(subcommand)]
        action: EvalAction,
    },
    /// 규칙 팩 lint·서명·검증 (9단계)
    Pack,
    /// 로컬 웹 화면 (127.0.0.1): 문서를 올려 개인정보를 가리고 PDF·PNG로 받기
    Serve(ServeArgs),
    /// 정답 라벨이 없는 PDF·그림 폴더를 가려서 채점용 결과 폴더 만들기 (하위 폴더 이름 = 양식 이름)
    MaskFiles(MaskFilesArgs),
    /// 빈 서식 PDF에 가짜 값을 채워 테스트 그림 만들기 (출력은 mask-files --input에 그대로 넣는다)
    FillForms(FillFormsArgs),
    /// 사람이 채점하는 화면 (127.0.0.1): 원본과 가린 그림을 나란히 보고 틀린 곳을 드래그로 표시
    Grade(GradeArgs),
}

#[derive(Debug, clap::Args)]
struct MaskFilesArgs {
    /// 입력 폴더: 양식마다 하위 폴더를 두고 그 안에 PDF·PNG·JPG를 넣는다
    #[arg(long)]
    input: PathBuf,
    /// 결과 폴더 (보통 data\test_<이름> — grade 화면이 data 바로 아래 폴더를 읽는다)
    #[arg(long)]
    out: PathBuf,
    /// SLM llama-server 주소 (응답 없으면 규칙·NER만)
    #[arg(long, default_value = "http://127.0.0.1:8089")]
    slm_url: String,
    /// SLM 끄기
    #[arg(long)]
    no_slm: bool,
    /// 민감정보(건강·노조·전과·종교·정치)를 가릴지 (true/false). 없으면 규칙 팩 정책대로. 켜면 SLM 서버가 있어야 찾는다
    #[arg(long)]
    sensitive: Option<bool>,
    /// VLM 줄 읽기 llama-server 주소 (PaddleOCR-VL, 응답 없으면 OCR 글 그대로)
    #[arg(long, default_value = "http://127.0.0.1:8090")]
    vl_url: String,
    /// VLM 줄 읽기 끄기
    #[arg(long)]
    no_vl: bool,
    /// VLM 줄 읽기를 OCR 신뢰도가 이 값 미만인 줄에만 (0 = 모든 줄)
    #[arg(long, default_value_t = 0.0)]
    vlm_read_below: f32,
    /// 규칙 팩 TOML
    #[arg(long, default_value = rulepack::DEFAULT_PACK)]
    pack: PathBuf,
    /// 변경 사항 (채점 화면의 실행 목록에 보임)
    #[arg(long, default_value = "")]
    note: String,
    #[command(flatten)]
    ocr: OcrArgs,
}

#[derive(Debug, clap::Args)]
struct FillFormsArgs {
    /// 입력 폴더: 양식마다 하위 폴더를 두고 그 안에 빈 서식 PDF를 넣는다
    #[arg(long)]
    input: PathBuf,
    /// 출력 폴더
    #[arg(long)]
    out: PathBuf,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// 양식마다 만들 부수 (홀수 번째는 인쇄 글씨, 짝수 번째는 손글씨)
    #[arg(long, default_value_t = 2)]
    copies: usize,
    /// PDF 하나에서 내보낼 쪽 수 상한 (값을 못 채운 쪽은 세지 않음)
    #[arg(long, default_value_t = 3)]
    max_pages: usize,
}

#[derive(Debug, clap::Args)]
struct GradeArgs {
    /// 결과 폴더들이 든 폴더
    #[arg(long, default_value = "data")]
    data: PathBuf,
    /// 화면 포트 (127.0.0.1에서만 열림)
    #[arg(long, default_value_t = 8071)]
    port: u16,
    /// 시작하면 브라우저로 열기
    #[arg(long)]
    open: bool,
}

#[derive(Debug, clap::Args)]
struct ServeArgs {
    /// 화면 포트 (127.0.0.1에서만 열림)
    #[arg(long, default_value_t = 8070)]
    port: u16,
    /// SLM llama-server 주소 (응답 없으면 규칙·NER만)
    #[arg(long, default_value = "http://127.0.0.1:8089")]
    slm_url: String,
    /// SLM 끄기
    #[arg(long)]
    no_slm: bool,
    /// 민감정보(건강·노조·전과·종교·정치)를 가릴지 (true/false). 없으면 규칙 팩 정책대로. 켜면 SLM 서버가 있어야 찾는다
    #[arg(long)]
    sensitive: Option<bool>,
    /// VLM 줄 읽기 llama-server 주소 (PaddleOCR-VL, 응답 없으면 OCR 글 그대로)
    #[arg(long, default_value = "http://127.0.0.1:8090")]
    vl_url: String,
    /// VLM 줄 읽기 끄기
    #[arg(long)]
    no_vl: bool,
    /// VLM 줄 읽기를 OCR 신뢰도가 이 값 미만인 줄에만 (0 = 모든 줄)
    #[arg(long, default_value_t = 0.0)]
    vlm_read_below: f32,
    /// 규칙 팩 TOML
    #[arg(long, default_value = rulepack::DEFAULT_PACK)]
    pack: PathBuf,
    #[command(flatten)]
    ocr: OcrArgs,
    /// 시작하면 브라우저로 열기
    #[arg(long)]
    open: bool,
}

#[derive(Debug, Subcommand)]
enum FormsAction {
    /// 원본 PDF에서 쪽별 텍스트(글자 위치 포함)·PNG 추출, 양식별로 나누기 (1-1)
    Extract(ExtractArgs),
}

#[derive(Debug, clap::Args)]
struct ExtractArgs {
    /// 입력 PDF (한컴 뷰어에서 뽑은 표준근로계약서 원본)
    #[arg(long, default_value = forms::DEFAULT_INPUT)]
    input: PathBuf,
    /// 출력 폴더
    #[arg(long, default_value = forms::DEFAULT_OUT)]
    out: PathBuf,
    /// PNG 해상도
    #[arg(long, default_value_t = 200.0)]
    dpi: f32,
    /// 글자 박스를 그린 확인용 PNG(page_XX.overlay.png)도 저장
    #[arg(long)]
    overlay: bool,
}

#[derive(Debug, clap::Args)]
struct SynthArgs {
    /// 생성 방식
    #[arg(long, value_enum)]
    mode: SynthMode,
    /// 생성할 문서 수
    #[arg(long)]
    n: u32,
    /// 랜덤 시드 (같은 시드면 같은 데이터)
    #[arg(long)]
    seed: u64,
    /// 출력 폴더 (비어 있어야 함). 기본: data/{mode}_s{seed}
    #[arg(long)]
    out: Option<PathBuf>,
    /// 이미지 생성 병렬 스레드 수 (결과는 스레드 수와 관계없이 같음)
    #[arg(long, default_value_t = 4)]
    threads: usize,
    /// 처음 보는 서식 시험: 이 폴더의 템플릿으로 텍스트 세트를 만든다 (--mode text만)
    #[arg(long)]
    templates: Option<PathBuf>,
    /// 개발용 변형 세트: 부분 가림 주민번호·생년월일 키·날짜 형식·변형 특약 문장 (--mode text만, 개발용 시드에만)
    #[arg(long)]
    variants: bool,
}

#[derive(Debug, Subcommand)]
enum EvalAction {
    /// docs/issues.md 자동 영역 갱신 + 목표 미달 이슈 자동 등록 + docs/run_log.md에 실행 추가
    Issues,
    /// 지금까지의 results/*.json을 실행 기록(results/runs)으로 등록 (한 번만)
    Backfill,
    /// 로컬 관리자 페이지 생성 (results/dashboard/index.html)
    Dashboard,
}

#[derive(Debug, clap::Args)]
struct RunImagesArgs {
    /// 이미지·PDF 세트 폴더 (synth --mode image 출력)
    #[arg(long)]
    set: PathBuf,
    /// 결과 JSON
    #[arg(long)]
    out: PathBuf,
    /// 마스킹 결과 파일을 쓸 폴더 (없으면 안 씀). 쪽별 채점 기록(test_pages.jsonl)도 여기에 남김
    #[arg(long)]
    masked_out: Option<PathBuf>,
    /// 마스킹 결과 그림을 PNG 대신 JPG로 쓰고 확인용 _check.png는 쓰지 않음 (큰 세트를 돌릴 때 용량 줄이기)
    #[arg(long, requires = "masked_out")]
    masked_jpg: bool,
    /// llama-server 주소
    #[arg(long, default_value = "http://127.0.0.1:8089")]
    slm_url: String,
    /// SLM 끄기
    #[arg(long)]
    no_slm: bool,
    /// 민감정보(건강·노조·전과·종교·정치)를 가릴지 (true/false). 없으면 규칙 팩 정책대로. 켜면 SLM 서버가 있어야 찾는다
    #[arg(long)]
    sensitive: Option<bool>,
    /// 변경 사항 (실행 기록·docs/run_log.md에 남김)
    #[arg(long, default_value = "")]
    note: String,
    /// 이미지 경로도 특약 구역 전체를 SLM에 보냄 (E4b 구성)
    #[arg(long)]
    slm_section: bool,
    /// 규칙 팩 TOML (팩끼리 비교할 때)
    #[arg(long, default_value = rulepack::DEFAULT_PACK)]
    pack: PathBuf,
    #[command(flatten)]
    ocr: OcrArgs,
    /// 단계별 시간 측정 (검출 시간용 검출기를 하나 더 올림 — 메모리 늘어남). 기본 끔
    #[arg(long)]
    stage_timing: bool,
    /// PaddleOCR-VL 줄 재읽기 시험 (팩 [vl] 필요, VL llama-server를 먼저 띄움). 기본 끔
    #[arg(long)]
    vl: bool,
    /// PaddleOCR-VL llama-server 주소
    #[arg(long, default_value = "http://127.0.0.1:8090")]
    vl_url: String,
    /// VL 줄 재읽기 프롬프트 (qwen = Qwen3.5 + mmproj 서버용, 비교 C2). 없으면 PaddleOCR-VL `OCR:`
    #[arg(long)]
    vl_prompt: Option<String>,
    /// OCR 오인식 보정 탐지 — 저신뢰 OCR 줄을 SLM에 보내 틀린 글자 그대로의 개인정보를 짚게 함 (비교 C1)
    #[arg(long)]
    slm_fix: bool,
    /// VLM 직접 추출 — OCR 없이 쪽 이미지를 SLM 서버(mmproj)에 보내 상자로 가림 (비교 B)
    #[arg(long)]
    vlm_direct: bool,
    /// VLM 줄 읽기 — OCR 검출 줄마다 글을 VLM(`--vl-url`, `--vl-prompt`)이 읽어 OCR 인식 결과를 바꿈 (비교 D, D1~D4 이미지만)
    #[arg(long)]
    vlm_read: bool,
    /// VLM 줄 읽기를 OCR 신뢰도가 이 값 미만인 줄에만 (0 = 모든 줄)
    #[arg(long, default_value_t = 0.0)]
    vlm_read_below: f32,
}

#[derive(Debug, clap::Args)]
struct EvalTextArgs {
    /// 실험: e1(규칙) / e2(규칙+NER) / e4(규칙+NER+SLM)
    #[arg(long)]
    exp: String,
    /// 텍스트 세트 폴더 (labels.jsonl)
    #[arg(long, default_value = "data/text_s43")]
    set: PathBuf,
    /// 결과 JSON (기본 results/{exp}.json)
    #[arg(long)]
    out: Option<PathBuf>,
    /// llama-server 주소 (e4)
    #[arg(long, default_value = "http://127.0.0.1:8089")]
    slm_url: String,
    /// 앞에서 n건만 (빠른 확인용)
    #[arg(long)]
    limit: Option<usize>,
    /// 변경 사항 (실행 기록·docs/run_log.md에 남김)
    #[arg(long, default_value = "")]
    note: String,
    /// 규칙 팩 TOML (팩끼리 비교할 때)
    #[arg(long, default_value = rulepack::DEFAULT_PACK)]
    pack: PathBuf,
}

/// OCR 설정 (없으면 `ocr::OcrOptions::default()`)
#[derive(Debug, Clone, clap::Args)]
struct OcrArgs {
    /// OCR 입력의 붉은 픽셀(도장)을 회색으로 (true/false)
    #[arg(long)]
    red_suppress: Option<bool>,
    /// 세로 해상도가 낮은 입력(줄 반복·세로 dpi 낮음)을 OCR 전에 세로 보간 (true/false)
    #[arg(long)]
    fax_restore: Option<bool>,
    /// 검출 입력 긴 변 상한(px)
    #[arg(long)]
    det_limit_side: Option<u32>,
    /// 검출 픽셀 임계값
    #[arg(long)]
    det_thresh: Option<f32>,
    /// 검출 박스 임계값
    #[arg(long)]
    det_box_thresh: Option<f32>,
    /// 신뢰도가 이 값 미만인 줄만 변형으로 다시 읽음 (0 = 끔)
    #[arg(long)]
    reread_below: Option<f32>,
    /// 재인식을 인식기만으로 (조각마다 검출하지 않음, true/false)
    #[arg(long)]
    reread_rec_only: Option<bool>,
    /// 재인식 병렬 스레드 수 (1 = 순차)
    #[arg(long)]
    reread_threads: Option<usize>,
}

impl OcrArgs {
    fn options(&self) -> ocr::OcrOptions {
        let d = ocr::OcrOptions::default();
        ocr::OcrOptions {
            red_suppress: self.red_suppress.unwrap_or(d.red_suppress),
            fax_restore: self.fax_restore.unwrap_or(d.fax_restore),
            det_limit_side: self.det_limit_side.unwrap_or(d.det_limit_side),
            det_thresh: self.det_thresh.unwrap_or(d.det_thresh),
            det_box_thresh: self.det_box_thresh.unwrap_or(d.det_box_thresh),
            reread_below: self.reread_below.unwrap_or(d.reread_below),
            reread_rec_only: self.reread_rec_only.unwrap_or(d.reread_rec_only),
            reread_threads: self.reread_threads.unwrap_or(d.reread_threads),
        }
    }
}

#[derive(Debug, clap::Args)]
struct OcrDiagArgs {
    /// 개발용 세트 폴더 (여러 번 지정). 평가용 세트(eval*·text_*·holdout)는 거부
    #[arg(long = "set", required = true)]
    sets: Vec<PathBuf>,
    /// 출력 폴더 (crops/·cases.json·summary.md)
    #[arg(long, default_value = "results/ocr_diag")]
    out: PathBuf,
    /// 규칙 팩 TOML
    #[arg(long, default_value = rulepack::DEFAULT_PACK)]
    pack: PathBuf,
    /// 손글씨 PII 값이 걸친 저신뢰 OCR 줄(재인식 대상이었거나 신뢰도 < 0.9)과 OCR 줄이 없는 값 박스를 잘라
    /// 이 폴더에 저장 (`hand_lines.json` + PNG — 외부 OCR 비교 실측용)
    #[arg(long)]
    hand_lines: Option<PathBuf>,
    #[command(flatten)]
    ocr: OcrArgs,
}

#[derive(Debug, clap::Args)]
struct ReportArgs {
    /// 데이터 세트 폴더 (synth 출력, 여러 번 지정)
    #[arg(long = "set", required = true)]
    sets: Vec<PathBuf>,
    /// 리포트 파일
    #[arg(long, default_value = "results/data_report.md")]
    out: PathBuf,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SynthMode {
    /// 이미지·PDF 렌더링 + 열화
    Image,
    /// 텍스트 + spans만 (렌더링 없음)
    Text,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Forms {
            action: FormsAction::Extract(args),
        } => forms::extract(&forms::ExtractOptions {
            input: args.input,
            out: args.out,
            dpi: args.dpi,
            overlay: args.overlay,
        }),
        Command::Synth(args) => synth_cmd::run(&synth_cmd::SynthOptions {
            image: matches!(args.mode, SynthMode::Image),
            n: args.n as usize,
            seed: args.seed,
            templates: args.templates,
            variants: args.variants,
            out: args.out.unwrap_or_else(|| {
                let mode = match args.mode {
                    SynthMode::Image => "image",
                    SynthMode::Text => "text",
                };
                PathBuf::from(format!("data/{mode}_s{}", args.seed))
            }),
            threads: args.threads,
        }),
        Command::DataReport(args) => report::run(&args.sets, &args.out),
        Command::FinalReport { out } => final_report::run(&out),
        Command::OcrDiag(a) => ocr_diag::run(&ocr_diag::Options {
            ocr: a.ocr.options(),
            sets: a.sets,
            out: a.out,
            pack: a.pack,
            hand_lines: a.hand_lines,
        }),
        Command::Serve(a) => serve::run(&serve::Options {
            port: a.port,
            pack: a.pack,
            slm_url: (!a.no_slm).then_some(a.slm_url),
            vl_url: (!a.no_vl).then_some(a.vl_url),
            vlm_read_below: a.vlm_read_below,
            sensitive: a.sensitive,
            ocr: a.ocr.options(),
            open: a.open,
        }),
        Command::MaskFiles(a) => mask_files::run(&mask_files::Options {
            input: a.input,
            out: a.out,
            pack: a.pack,
            slm_url: (!a.no_slm).then_some(a.slm_url),
            vl_url: (!a.no_vl).then_some(a.vl_url),
            vlm_read_below: a.vlm_read_below,
            sensitive: a.sensitive,
            ocr: a.ocr.options(),
            note: a.note,
        }),
        Command::FillForms(a) => fill_forms::run(&fill_forms::Options {
            input: a.input,
            out: a.out,
            seed: a.seed,
            copies: a.copies,
            max_pages: a.max_pages,
        }),
        Command::Grade(a) => grade::run(&grade::Options {
            data: a.data,
            port: a.port,
            open: a.open,
        }),
        Command::RunImages(a) => run_images::run(&run_images::Options {
            set: a.set,
            out: a.out,
            masked_out: a.masked_out,
            masked_jpg: a.masked_jpg,
            slm_url: (!a.no_slm).then_some(a.slm_url),
            note: a.note,
            slm_section: a.slm_section,
            sensitive: a.sensitive,
            ocr: a.ocr.options(),
            stage_timing: a.stage_timing,
            pack: a.pack,
            vl_url: (a.vl || a.vlm_read).then_some(a.vl_url),
            vl_prompt: a.vl_prompt,
            slm_fix: a.slm_fix,
            vlm_direct: a.vlm_direct,
            vlm_read: a.vlm_read,
            vlm_read_below: a.vlm_read_below,
        }),
        Command::EvalText(a) => eval_text::run(&eval_text::Options {
            out: a
                .out
                .unwrap_or_else(|| PathBuf::from(format!("results/{}.json", a.exp))),
            set: a.set,
            exp: a.exp,
            slm_url: a.slm_url,
            limit: a.limit,
            note: a.note,
            pack: a.pack,
        }),
        Command::Ocr => not_yet("ocr", "8"),
        Command::Detect => not_yet("detect", "9~11"),
        Command::Mask => not_yet("mask", "12"),
        Command::Eval { action } => match action {
            EvalAction::Issues => eval_cmd::issues(),
            EvalAction::Backfill => eval_cmd::backfill(),
            EvalAction::Dashboard => eval_cmd::dashboard(),
        },
        Command::Pack => not_yet("pack", "9"),
    }
}

fn not_yet(name: &str, stage: &str) -> Result<()> {
    bail!("`{name}`은(는) 아직 구현되지 않았습니다 (PLAN.md {stage}단계)")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_documented_commands() {
        let cli = Cli::try_parse_from(["pii-mask", "forms", "extract"]).unwrap();
        match cli.command {
            Command::Forms {
                action: FormsAction::Extract(args),
            } => {
                assert_eq!(args.input, PathBuf::from(forms::DEFAULT_INPUT));
                assert_eq!(args.out, PathBuf::from(forms::DEFAULT_OUT));
                assert_eq!(args.dpi, 200.0);
                assert!(!args.overlay);
            }
            other => panic!("forms extract로 파싱되어야 함: {other:?}"),
        }

        let cli = Cli::try_parse_from([
            "pii-mask", "synth", "--mode", "image", "--n", "100", "--seed", "42",
        ])
        .unwrap();
        match cli.command {
            Command::Synth(args) => {
                assert!(matches!(args.mode, SynthMode::Image));
                assert_eq!(args.n, 100);
                assert_eq!(args.seed, 42);
            }
            other => panic!("synth로 파싱되어야 함: {other:?}"),
        }

        assert!(Cli::try_parse_from(["pii-mask", "eval", "issues"]).is_ok());
        for sub in ["ocr", "detect", "mask", "pack"] {
            assert!(Cli::try_parse_from(["pii-mask", sub]).is_ok(), "{sub}");
        }
    }
}
