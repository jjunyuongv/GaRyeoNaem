//! 규칙 팩 스키마·로딩·검증 (PLAN.md 1장·9단계)
//!
//! 팩은 데이터만 담는다 (정규식·검증기 이름·문맥 키워드·양식 키·SLM 트리거·서명란 앵커·마스킹 정책).
//! 검증기 코드는 앱(`detect-rules`)에 내장. 판정용 범위: 스키마 검사 + 정규식 컴파일 + `\d`·`\w` 금지 +
//! **고유식별정보 정책 고정 검사**. 서명 검증·lint 상세·내장 테스트·롤백은 후속 (PLAN.md 일정 변경).
//! 검증기 이름은 [`Validator`] 열거형으로 받아, 모르는 이름이면 불러올 때 오류가 난다.

use std::collections::BTreeMap;
use std::path::Path;

use pii_core::Label;
use regex::Regex;
use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum PackError {
    #[error("규칙 팩 파일을 읽을 수 없습니다: {path}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("규칙 팩 형식 오류: {0}")]
    Parse(String),
    #[error("규칙 팩 거부:\n  - {}", .0.join("\n  - "))]
    Rejected(Vec<String>),
}

/// 기본 규칙 팩 경로 (작업 폴더 기준). CLI `--pack`의 기본값 (0.2.0부터 SALARY도 가림 — ISSUE-009)
pub const DEFAULT_PACK: &str = "assets/rulepacks/kr-contract-0.2.0.toml";

/// 앱에 내장된 검증기 (팩은 이 이름만 참조할 수 있다 — 모르는 이름은 불러올 때 오류)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Validator {
    /// 주민·외국인등록번호 13자리: 생년월일·성별코드 (체크섬 무관). 가림 문자가 섞이면 보이는 앞자리를 날짜 검사
    Id13,
    /// 생년월일로 가능한 날짜 (형식·실제 날짜·나이 범위 — 범위는 앱 상수)
    Date,
    /// 사업자등록번호 체크섬 + 개인사업자 유형 코드
    BiznoIndividual,
    /// 운전면허번호 자릿수·지역코드
    License,
    /// 숫자가 모두 같지 않음
    NotAllSame,
    /// 계좌 자릿수 (휴대전화 모양 제외)
    Account,
}

/// 문맥 키워드(`need_context`·`deny_context`)를 찾는 범위
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextScope {
    /// 매치 앞쪽 `window` 글자 (줄·문장 경계를 넘을 수 있음)
    Chars,
    /// 매치가 든 구간 (`window` 무시). 구간 = 텍스트는 같은 문장(탭·줄바꿈·문장 끝으로 끊음),
    /// 이미지는 같은 OCR 줄(표면 같은 칸 — 탭·줄바꿈으로 끊음).
    /// `need_context`는 값의 앞뒤를 모두 보고, `deny_context`는 값 앞쪽만 본다 (뒤 문장의 단어로 버리지 않게).
    /// 팩의 `context_key_line_max_chars`가 0보다 크면 바로 윗줄이 "키 줄"(숫자 없고 짧음)일 때 앞쪽에 더한다
    Sentence,
}

/// 양식 키와 그 값 칸의 라벨 (필드 영역·빈 값 영역 — 마스킹 정책 적용과 오탐 라벨별 집계용)
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyLabel {
    pub key: String,
    pub label: Label,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Meta {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatternDef {
    pub id: String,
    pub label: Label,
    pub regex: String,
    /// 값 위치 = 이 이름의 캡처 그룹 (없으면 전체 일치)
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub validator: Option<Validator>,
    /// 이 단어 중 하나가 문맥 범위([`ContextScope`]) 안에 있어야 함
    #[serde(default)]
    pub need_context: Vec<String>,
    /// 이 단어가 문맥 범위 안에 있으면 버림
    #[serde(default)]
    pub deny_context: Vec<String>,
    /// 문맥 범위가 `chars`일 때 앞쪽 글자 수 (`sentence`면 쓰지 않음)
    #[serde(default = "default_window")]
    pub window: usize,
    /// 앞뒤가 숫자(또는 하이픈+숫자)면 버림 — 더 긴 번호의 일부를 잡지 않게
    #[serde(default = "yes")]
    pub digit_boundary: bool,
    /// 문서 전체에 이 낱말 가운데 하나가 있을 때만 이 규칙을 쓴다 (빈칸은 무시하고 찾는다, 비어 있으면 늘 씀).
    /// 표로 된 서식은 금액 칸 가까이에 문맥 낱말이 없다 — 임금대장의 금액은 서식 제목으로만 급여인 줄 안다
    #[serde(default)]
    pub doc_context: Vec<String>,
}

fn default_window() -> usize {
    30
}

fn yes() -> bool {
    true
}

pub mod address;
pub mod keys;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NameFilterDef {
    pub stopwords: Vec<String>,
    /// NER이 이름으로 잡은 글을 이름의 모양으로 한 번 더 거른다 ([`RulePack::is_not_a_ner_name`])
    #[serde(default)]
    pub ner_shape: bool,
    /// 키 옆에서 규칙이 잡은 이름도 모양으로 거른다 ([`RulePack::is_not_a_key_name`]): 긴 낱말의 앞부분, 회사 이름
    #[serde(default)]
    pub key_shape: bool,
    /// 이 낱말로 끝나는 글은 회사·기관 이름이다 (예: "건설", "약국"). `key_shape`·`ner_shape`가 켜져 있을 때 쓴다
    #[serde(default)]
    pub org_suffixes: Vec<String>,
    /// NER 이름을 칸 단위로 다듬는다 (0.3.0, [`RulePack::ner_name_cells`]): 탭·줄바꿈을 넘은 탐지를 칸마다 나누고,
    /// 칸 앞의 이름 키("성명")를 떼고, 쉼표·가운뎃점·괄호로 나열된 글 사이에 있는 것은 버린다
    #[serde(default)]
    pub ner_cells: bool,
    /// 끊겨 읽힌 주소의 앞부분까지 가린다 ([`address`]): NER 주소의 시작을 앞의 시·도 이름까지 넓히고,
    /// 주소 칸 이름 뒤에 낱말마다 끊겨 이어진 주소를 찾는다
    #[serde(default)]
    pub address_head: bool,
    /// NER 이름·주소가 칸 이름("성명", "주소")부터 잡혔으면 시작을 칸 이름 뒤로 옮긴다 (0.3.0, [`keys`])
    #[serde(default)]
    pub ner_key_strip: bool,
}

/// 흔한 성 (한 글자). 글이 사람 이름일 수 있는지 볼 때 쓴다
pub const SURNAMES: &str = "김이박최정강조윤장임한오서신권황안송류유전홍고문양손배백허남심노하곽성차주우구민진지엄채원천방공현함변염여추도소석선설마길연위표명기반왕금옥육인맹제모탁국어은편용나봉예팽피감음빈범좌견승태";
/// 두 글자 성
pub const SURNAMES2: [&str; 7] = ["남궁", "황보", "제갈", "선우", "독고", "사공", "서문"];
/// 이름 바로 뒤에 붙는 조사·호칭의 첫 글자
/// 주소에 드는 행정구역·도로 글자
const ADDRESS_MARKS: &str = "시군구읍면동로길리도";
/// 이름 뒤로 같은 칸에 한글이 이만큼 이어지면 문장이다 ([`RulePack::key_name_in_sentence`])
const SENTENCE_MIN_HANGUL: usize = 6;
const NAME_SUFFIXES: &str = "은는이가의을를과와에님씨도만께";

/// 필드 영역 마스킹 (이미지): 이 양식 키의 값 칸 전체를 가린다
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldsDef {
    pub keys: Vec<KeyLabel>,
    /// 값 칸을 좁게 잡는다 (0.3.0): 키 바로 뒤의 괄호 덧말("(성명)")을 건너뛰고, 같은 줄의 다음 키에서 멈추고,
    /// 또렷한 인쇄 글자인데 값의 모양이 아니면 만들지 않고, 탐지가 이미 덮은 글자는 빼고 남은 글자만 가린다
    #[serde(default)]
    pub strict: bool,
    /// 키 옆에 네모 글자칸이 늘어서 있을 때만 쓰는 키 (0.3.0). `keys`에 넣으면 같은 줄의 값까지 가려서 넣지 못한 키 —
    /// "전화번호"는 사업주 전화 줄에도 나와서 값 칸 전체를 가리면 회사 번호가 가려진다. 글자칸은 사람이 한 글자씩 적는 칸이라
    /// 그 안의 글자는 적힌 값이다
    #[serde(default)]
    pub box_keys: Vec<KeyLabel>,
    /// 표의 열 머리글이 생년월일 키이고 그 아래 칸에 날짜만 적혀 있으면 생년월일로 가린다 (0.3.0).
    /// 생년월일 규칙은 날짜 바로 앞에 키가 있을 때만 잡아서, 가족 표의 생년월일 열을 놓친다 (crates/eval/src/column.rs)
    #[serde(default)]
    pub column_dates: bool,
    /// 번호만 가리는 라벨 (0.3.0, 예: `ACCOUNT`). 규칙이 번호를 찾은 줄에서는 같은 라벨의 짐작 사각형(필드·빈 값·잉크)을
    /// 번호가 시작하는 곳에서 자른다 — 번호 앞의 글(은행 이름)은 가리지 않는다. 번호를 못 찾은 줄은 그대로 둔다
    #[serde(default)]
    pub number_only: Vec<Label>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlmDef {
    pub triggers: Vec<String>,
    /// SLM이 이 단어만 돌려주면 버림
    #[serde(default)]
    pub generic: Vec<String>,
    /// 트리거가 이 낱말 안에서 걸린 것은 세지 않는다 (예: "분쟁의" 안의 `쟁의`, "정당한" 안의 `정당`).
    /// 낱말마다 트리거를 하나 이상 품어야 하고 트리거와 같으면 안 된다 (팩 검사에서 거부)
    #[serde(default)]
    pub trigger_exclude: Vec<String>,
    /// 구역을 여는 조·항목 제목 (공백 없이 적는다, 예: "기타"). 줄 머리 번호(`제10조`·`11.`)를 뗀 제목이
    /// 이 낱말과 같으면 그 아래 줄은 트리거 없이도 SLM에 보낸다 — 특약 구역 구성(E4b)에서만 쓰인다
    #[serde(default)]
    pub section_titles: Vec<String>,
    /// 구역 제목 단어("특약")가 이 낱말 안에서만 걸린 줄은 구역을 열지 않는다 (예: 문서 제목 "근무조건계약특약서"의 "특약서")
    #[serde(default)]
    pub section_exclude: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignatureDef {
    pub anchors: Vec<String>,
    pub worker: Vec<String>,
    pub employer: Vec<String>,
    pub guardian: Vec<String>,
    /// 소속 키워드를 찾는 범위: 앵커 위 줄 수
    pub lines_above: usize,
    /// 이 키 뒤 값이 비어 읽히면 키 오른쪽 칸을 가림
    #[serde(default)]
    pub empty_value_keys: Vec<KeyLabel>,
    /// 앵커가 안 보여도 서명 줄로 보는 줄 머리 (이름 키). 줄 끝을 앵커로 삼는다
    #[serde(default)]
    pub sign_line_keys: Vec<String>,
    /// 서명 줄 이름 칸 (`sign_line_keys`로 시작하는 줄의 키 뒤 ~ 앵커 앞)을 덮는다. 앵커가 없으면 값 시작부터
    /// 줄 높이 × 이 배수만큼. 0이면 끔 (도장·서명에 가려 OCR이 이름 일부만 읽는 경우 — ISSUE-010)
    #[serde(default)]
    pub name_width_h: f32,
    /// 서명 줄 이름 칸의 위아래 여유 (줄 높이 배수)
    #[serde(default)]
    pub name_pad_h: f32,
    /// 서명 줄 이름 칸을 같은 줄·같은 행 오른쪽에서 멈추는 다른 필드 키 (예: 전화·TEL). 전화번호 모양(숫자 7개 이상)에서도 멈춤
    #[serde(default)]
    pub name_stop_keys: Vec<String>,
    /// 서명란 앵커를 재인식 전 원래 줄(`OcrPage::replaced`)에서도 찾는다 (하나라도 있으면 인정)
    #[serde(default)]
    pub anchor_in_original: bool,
    /// 서명이 겹쳐 쓰여 잘못 읽힌 앵커도 앵커로 본다 (0.3.0): 괄호 하나로 된 짧은 줄이 "서"로 시작하거나
    /// 비어 있고("(서인)", "(서정인)", "()"), 폭이 글자 셋 이상이고, 흐리게 읽혔거나 줄 박스가 보통 줄보다 높을 때
    #[serde(default)]
    pub broken_anchor: bool,
    /// OCR이 못 읽은 서명을 잉크로 찾는다 (0.3.0, `[ink]` 필요 — crates/detect-seal/src/unread.rs)
    #[serde(default)]
    pub unread_ink: bool,
}

/// 마스크 박스 (팩 `[mask]`, 없으면 예전 방식 — 글자 박스 + 위아래 8%·좌우 30%). 값은 줄 높이 배수
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaskDef {
    /// 좌우 여백
    pub pad_x_h: f32,
    /// 위아래 여백 (줄 박스 윗변·아랫변 밖으로, 이웃 줄에서 멈춤)
    pub pad_y_h: f32,
    /// 같은 줄에서 이 간격 이하인 박스는 합친다
    pub merge_gap_h: f32,
    /// 같은 OCR 줄에 속한 마스크 사각형(출처 무관, 서명란 제외)의 x 범위를 하나로 합쳐 줄 높이 전체를 덮는다 (구멍 메우기)
    #[serde(default)]
    pub fill_line: bool,
    /// 줄 메움에서 이 간격(줄 높이 배수) 이하로 떨어진 사각형끼리만 합친다. 0이면 줄 전체를 하나로
    #[serde(default)]
    pub fill_gap_h: f32,
    /// 마스크 모양 정리 (`mask::shape`): 표 칸 채우기·높이 통일·같은 줄 합치기. 아래 값은 쪽 표준 줄 높이 H 배수
    #[serde(default)]
    pub shape: bool,
    /// 표 칸 찾기 (값을 둘러싼 가로·세로 선)
    #[serde(default)]
    pub table_cells: bool,
    /// 표 칸으로 인정하는 최대 높이
    #[serde(default)]
    pub cell_max_h: f32,
    /// 표가 아닐 때 높이
    #[serde(default)]
    pub line_h: f32,
    /// 원래 높이가 이 배수를 넘으면 큰 값(손글씨)으로
    #[serde(default)]
    pub big_ratio: f32,
    /// 큰 값 높이
    #[serde(default)]
    pub big_h: f32,
    /// 좌우 여백
    #[serde(default)]
    pub shape_pad_h: f32,
    /// 같은 줄 합치기 간격
    #[serde(default)]
    pub shape_gap_h: f32,
    /// 기울어진 긴 줄의 탐지·줄 메움 사각형을 줄 높이 × 이 값 폭 조각으로 나눔 (0 = 끔)
    #[serde(default)]
    pub tilt_split_h: f32,
    /// 줄 메움을 하지 않는 잡음 줄: 줄 높이(왼변 길이)가 쪽 표준 줄 높이 H × 이 값을 넘는 OCR 줄 (0 = 제한 없음).
    /// 대각선 워터마크가 큰 줄로 읽히면 그 줄에 걸친 사각형이 모두 하나로 합쳐짐
    #[serde(default)]
    pub fill_max_line_h: f32,
    /// 짐작으로 잡은 칸(서명란·빈 값·서명 줄 이름)을 그 안에 실제로 적힌 범위로 줄인다. 적힌 것이 없는 빈 값 칸은 가리지 않음.
    /// 잉크 판정은 `[ink]` 값을 쓴다 (`[ink]` 필요)
    #[serde(default)]
    pub tight: bool,
    /// 줄인 칸의 둘레 여백 (H 배수)
    #[serde(default)]
    pub tight_pad_h: f32,
    /// 칸을 줄일 때 적힌 것으로 보는 기준: 주변 종이 밝기보다 이 값(휘도 0~255) 넘게 어두운 픽셀.
    /// 고정 밝기가 아니라 종이와의 차이로 본다 — 그림자가 진 사진 쪽은 종이 전체가 어두움
    #[serde(default)]
    pub tight_contrast: u8,
    /// 마스킹 박스 규격 맞추기 (`tight` 필요): 쪽마다 잉크로 기본 글자 높이 G와 규격 높이 단계를 뽑아 모든 박스가
    /// 그 높이 가운데 하나를 쓰게 한다. 붙어 있는 박스는 한 묶음으로 같은 높이 (crates/detect-seal/src/fit.rs)
    #[serde(default)]
    pub fit: bool,
    /// 잉크 위아래 여백 (G 배수)
    #[serde(default)]
    pub fit_pad: f32,
    /// 높이 차가 이 값(G 배수) 이하인 박스끼리 같은 규격 높이를 쓴다. 박스는 위아래로 이 값의 절반까지만 커짐
    #[serde(default)]
    pub fit_step: f32,
    /// 서명·잉크 박스 가장자리에서 이어지는 획(서명 꼬리)을 따라 좌우로 넓히는 한도 (G 배수, 0 = 끔)
    #[serde(default)]
    pub fit_tail: f32,
    /// 표의 세로 칸막이 선을 찾아, 짐작으로 잡는 값 자리(필드·빈 값·잉크)가 옆 칸을 넘지 않게 하고
    /// 옆 칸이 다른 머리글이면 값 칸으로 보지 않는다 (crates/detect-seal/src/grid.rs)
    #[serde(default)]
    pub cells: bool,
    /// 줄 메움을 같은 값(같은 탐지·같은 영역)의 조각 사이에만 한다 (0.3.0). 서로 다른 값의 사각형을 이으면
    /// 그 사이의 사업주 전화·법조문까지 덮는다
    #[serde(default)]
    pub fill_same_value: bool,
    /// 마지막 정리 (0.3.0, crates/detect-seal/src/tidy.rs): 겹친 사각형을 하나로 합치고, 좌우 끝을 글자 사이 빈틈에 맞추고,
    /// 가는 조각과 적힌 것이 없는 짐작 사각형을 버린다. `tight`가 켜져 있어야 동작한다
    #[serde(default)]
    pub tidy: bool,
    /// 칸 이름과 값이 한 OCR 줄로 붙어 읽힌 자리("성명이미정")에서 사각형 왼쪽 끝을 두 글자 사이의 틈에 둔다
    /// (0.3.0, crates/detect-seal/src/joint.rs). `tidy`가 켜져 있어야 동작한다
    #[serde(default)]
    pub joints: bool,
}

/// 손글씨 잉크 찾기 (팩 `[ink]`, 없으면 끔 — ISSUE-010): OCR이 못 읽거나 잘못 읽은 손글씨 값을 이진화한 잉크 덩어리로 찾아
/// 개인정보 필드 키(`[fields] keys`)의 값 자리(같은 행 오른쪽·바로 아래 줄)에 있으면 가린다. 길이 값은 쪽 표준 줄 높이 H 배수
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InkDef {
    /// 잉크로 보는 밝기 상한 (휘도 0~255, 이 값 미만이 잉크)
    pub dark_max: u8,
    /// 인쇄 OCR 줄로 보는 최소 신뢰도 (이 줄 안의 잉크는 제외)
    pub printed_min_conf: f32,
    /// 인쇄 OCR 줄로 보는 최대 높이 (H 배수, 이보다 큰 줄은 손글씨가 섞인 줄로 보고 제외하지 않음)
    pub printed_max_h: f32,
    /// 표 선으로 지우는 가로·세로 잉크 연속 길이 (H 배수)
    pub rule_len_h: f32,
    /// 덩어리 묶음의 최소 크기 (긴 변, H 배수 — 잡티 제외)
    pub min_size_h: f32,
    /// 덩어리 묶음의 최대 높이 (H 배수 — 도장·서명 낙서 제외)
    pub max_size_h: f32,
    /// 같은 값으로 묶는 덩어리 사이 가로 간격 (H 배수)
    pub join_gap_h: f32,
    /// 같은 행으로 보는 위아래 여유 (키 줄 높이 절반 + 이 값 × H)
    pub row_pad_h: f32,
    /// 값 자리 폭 (키 끝에서 오른쪽으로, H 배수 — 같은 행의 다른 키 줄에서 멈춤)
    pub value_width_h: f32,
    /// 바로 아래 줄로 보는 깊이 (키 줄 아래로, H 배수 — 사이에 다른 OCR 줄이 있으면 아님)
    pub below_h: f32,
    /// 가림 여백 (덩어리 박스 둘레, H 배수)
    pub pad_h: f32,
    /// 값을 못 찾은 칸: 키 줄 같은 행 값 자리에 탐지 사각형(규칙·NER·SLM)이 없으면 인쇄 OCR 줄 안 잉크도 묶음에 넣음
    /// (OCR이 확신 있게 잘못 읽은 손글씨 값 — OCR 개선 17). false = 끔
    #[serde(default)]
    pub undetected_all_ink: bool,
    /// 키를 못 읽은 줄: 신뢰도 < 이 값인 키 아닌 줄이 필드 키 줄 바로 아래(`unknown_key_gap_h` × H 안, 같은 키 열 ± 1H)에 있고
    /// 키 줄 값 자리 앞에서 끝나면 그 행을 개인정보 키 줄로 봄 (라벨 = 위 키 줄 라벨). 값 자리에 탐지가 없을 때만 가림. 0 = 끔
    #[serde(default)]
    pub unknown_key_max_conf: f32,
    /// 키를 못 읽은 줄로 보는 위 키 줄과의 중심 거리 상한 (H 배수)
    #[serde(default)]
    pub unknown_key_gap_h: f32,
}

/// 손글씨 "전화" 칸 조건부 가림 (팩 `[ink_phone]`, `[ink]` 필요 — ISSUE-010): 전화 키(줄 어디서든, 공백 무시) 뒤 값을
/// OCR이 읽은 숫자로 판정해 휴대전화(`mobile_prefixes`, `mobile_min_digits` 이상)면 가리고, 확신 있게(줄 신뢰도 ≥ `sure_conf`)
/// 지역번호 유선·대표번호(`safe_prefixes`, 숫자 `safe_min_digits`~`safe_max_digits`)로 읽히면 안 가리고, 그 밖(저신뢰·못 읽음·
/// 잉크만)은 가린다. 가릴 때는 값 글자 박스 + 값 자리(키 뒤 `width_h` × H, 같은 행) 잉크 묶음, 라벨 PHONE
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InkPhoneDef {
    /// 전화 키 (공백 무시, 예: "전화:", "Phone number")
    pub keys: Vec<String>,
    /// 값 자리 폭 (H 배수, 같은 줄 `)`에서 멈춤)
    pub width_h: f32,
    pub mobile_prefixes: Vec<String>,
    pub mobile_min_digits: usize,
    pub safe_prefixes: Vec<String>,
    pub safe_min_digits: usize,
    pub safe_max_digits: usize,
    /// 이 신뢰도 이상으로 읽혀야 "확신 있게" 유선·대표번호
    pub sure_conf: f32,
}

/// PaddleOCR-VL 줄 재읽기 대상 고르기 (팩 `[vl]`, `run-images --vl`일 때만 — ISSUE-010 시험).
/// 대상 = 신뢰도 < `max_conf` + 손글씨로 판단(줄 높이 ≥ `hand_min_h` × H 또는 줄 안 잉크 중 색 잉크 비율 ≥ `hand_color_frac`)
/// + 필드 값 자리·잉크 묶음 사각형과 `overlap` 이상 겹침. VL 글에서 찾은 탐지는 줄 단위(줄 박스 + `pad_h` × H)로 더하기만 한다
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VlDef {
    /// 이 신뢰도 미만인 줄만
    pub max_conf: f32,
    /// 손글씨 판단: 줄 왼변 높이 ≥ 이 배수 × 쪽 표준 줄 높이 H
    pub hand_min_h: f32,
    /// 손글씨 판단: 줄 안 잉크(휘도 < 140) 중 색 잉크(파랑 등, 회색 아님) 비율
    pub hand_color_frac: f32,
    /// 필드 값 자리·잉크 묶음 사각형과 겹침 (작은 쪽 면적 대비)
    pub overlap: f32,
    /// 줄 단위 가림 여백 (H 배수)
    pub pad_h: f32,
    /// 쪽당 최대 VL 호출 수 (넘으면 신뢰도 낮은 줄부터)
    pub max_lines: usize,
    /// VL 글에서 찾은 값을 같은 쪽 다른 OCR 줄에서도 찾아 가림 (공백 무시 같은 문자열)
    pub propagate: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyDef {
    /// 가리지 않는 라벨 (고유식별정보는 넣을 수 없음)
    #[serde(default)]
    pub off: Vec<Label>,
    /// 같은 값 전파를 하지 않는 라벨 (예: SALARY — 흔한 금액이 벌금·식대 문장에도 퍼짐). 고유식별정보는 넣을 수 없음
    #[serde(default)]
    pub no_propagate: Vec<Label>,
    /// 같은 값 전파를 "그 라벨 패턴의 문맥이 있는 줄"로만 허용하는 라벨 (예: SALARY — 급여 문맥 줄에만 퍼짐).
    /// 줄 = 줄바꿈 사이(이미지는 같은 행) + 키 줄. need는 줄 전체, deny는 줄의 값 앞쪽. 고유식별정보는 넣을 수 없음
    #[serde(default)]
    pub propagate_need_context: Vec<Label>,
    /// 같은 값 전파 최소 길이 (공백 뺀 글자 수)
    pub propagate_min_chars: usize,
    /// 숫자로 시작하거나 끝나는 값은 그 바깥이 숫자(또는 `,`·`.`·`-` 건너 숫자)면 전파하지 않는다 (0.3.0).
    /// "200,000"이 "1,200,000" 안에서 가려지지 않게
    #[serde(default)]
    pub propagate_digit_boundary: bool,
    /// NER이 찾은 값은 전파하지 않는다 (0.3.0). 키 없이 잡은 값이라 잘못 잡으면 문서 전체로 퍼진다
    #[serde(default)]
    pub no_propagate_ner: bool,
    /// 쓰지 않는 규칙의 id (0.3.0). 라벨은 가리되 그 가운데 한 갈래만 끌 때 쓴다 — 예: PHONE은 가리고
    /// 기관·사업장의 유선전화·팩스(`landline`)는 가리지 않는다. 목록에서 빼면 켜진다
    #[serde(default)]
    pub off_patterns: Vec<String>,
    /// 서명란 소속별 가림 (worker / employer / guardian / unknown)
    pub signature: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackFile {
    pub context_scope: ContextScope,
    /// 문맥 키워드의 영문 대소문자를 무시하는가
    pub context_ignore_case: bool,
    /// `sentence` 범위에서 바로 윗줄을 키 줄로 볼 최대 글자 수 (앞뒤 공백 제외, 숫자가 없어야 함). 0 = 끔
    pub context_key_line_max_chars: usize,
    pub meta: Meta,
    pub pattern: Vec<PatternDef>,
    pub name_filter: NameFilterDef,
    #[serde(default)]
    pub fields: FieldsDef,
    pub slm: SlmDef,
    pub signature: SignatureDef,
    #[serde(default)]
    pub mask: Option<MaskDef>,
    #[serde(default)]
    pub ink: Option<InkDef>,
    #[serde(default)]
    pub vl: Option<VlDef>,
    #[serde(default)]
    pub ink_phone: Option<InkPhoneDef>,
    pub policy: PolicyDef,
}

/// 컴파일된 패턴
#[derive(Debug, Clone)]
pub struct Pattern {
    pub def: PatternDef,
    pub regex: Regex,
}

/// 검증을 통과한 팩
#[derive(Debug, Clone)]
pub struct RulePack {
    pub context_scope: ContextScope,
    pub context_ignore_case: bool,
    pub context_key_line_max_chars: usize,
    pub meta: Meta,
    pub patterns: Vec<Pattern>,
    pub name_filter: NameFilterDef,
    pub fields: FieldsDef,
    pub slm: SlmDef,
    pub signature: SignatureDef,
    pub mask: Option<MaskDef>,
    pub ink: Option<InkDef>,
    pub vl: Option<VlDef>,
    pub ink_phone: Option<InkPhoneDef>,
    pub policy: PolicyDef,
}

impl RulePack {
    pub fn load(path: &Path) -> Result<Self, PackError> {
        let src = std::fs::read_to_string(path).map_err(|source| PackError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Self::parse(&src)
    }

    pub fn parse(src: &str) -> Result<Self, PackError> {
        let file: PackFile = toml::from_str(src).map_err(|e| PackError::Parse(e.to_string()))?;
        let mut problems = Vec::new();
        // 고유식별정보는 정책으로 끌 수 없음 (CLAUDE.md 도메인 규칙)
        for l in &file.policy.off {
            if Label::ALWAYS_MASKED.contains(l) {
                problems.push(format!("고유식별정보 {l:?}는 끌 수 없음"));
            }
        }
        // 전파도 "문서 안 모든 위치를 가림"의 일부라 고유식별정보는 끌 수 없음
        for l in &file.policy.no_propagate {
            if Label::ALWAYS_MASKED.contains(l) {
                problems.push(format!("고유식별정보 {l:?}는 전파를 끌 수 없음"));
            }
        }
        for l in &file.policy.propagate_need_context {
            if Label::ALWAYS_MASKED.contains(l) {
                problems.push(format!("고유식별정보 {l:?}는 전파를 제한할 수 없음"));
            }
            if file.policy.no_propagate.contains(l) {
                problems.push(format!(
                    "{l:?}가 no_propagate와 propagate_need_context에 함께 있음"
                ));
            }
            let has_need = file
                .pattern
                .iter()
                .any(|p| p.label == *l && !p.need_context.is_empty());
            if !has_need {
                problems.push(format!(
                    "propagate_need_context {l:?}: need_context가 있는 패턴 없음"
                ));
            }
        }
        if file.context_key_line_max_chars > 0 && file.context_scope != ContextScope::Sentence {
            problems.push("context_key_line_max_chars는 sentence 범위에서만 씀".to_string());
        }
        if let Some(m) = &file.mask
            && [
                m.pad_x_h,
                m.pad_y_h,
                m.merge_gap_h,
                m.fill_gap_h,
                m.cell_max_h,
                m.line_h,
                m.big_ratio,
                m.big_h,
                m.shape_pad_h,
                m.shape_gap_h,
                m.tilt_split_h,
                m.fill_max_line_h,
                m.tight_pad_h,
                m.fit_pad,
                m.fit_step,
                m.fit_tail,
            ]
            .iter()
            .any(|v| !v.is_finite() || *v < 0.0)
        {
            problems.push("[mask] 값은 0 이상".to_string());
        }
        if file.mask.is_some_and(|m| m.tight) && file.ink.is_none() {
            problems.push("[mask] tight에는 [ink]가 필요함".to_string());
        }
        if file.mask.is_some_and(|m| m.fit && !m.tight) {
            problems.push("[mask] fit에는 tight가 필요함".to_string());
        }
        if file.mask.is_some_and(|m| m.tight && m.tight_contrast == 0) {
            problems.push("[mask] tight에는 tight_contrast(0보다 큰 값)가 필요함".to_string());
        }
        if let Some(k) = &file.ink
            && ([
                k.printed_min_conf,
                k.printed_max_h,
                k.rule_len_h,
                k.min_size_h,
                k.max_size_h,
                k.join_gap_h,
                k.row_pad_h,
                k.value_width_h,
                k.below_h,
                k.pad_h,
                k.unknown_key_max_conf,
                k.unknown_key_gap_h,
            ]
            .iter()
            .any(|v| !v.is_finite() || *v < 0.0)
                || k.dark_max == 0
                || k.rule_len_h <= 0.0
                || k.unknown_key_max_conf > 1.0
                || (k.unknown_key_max_conf > 0.0 && k.unknown_key_gap_h <= 0.0))
        {
            problems.push(
                "[ink] 값은 0 이상, dark_max·rule_len_h는 0보다 커야 함, unknown_key_max_conf ≤ 1 (켜면 unknown_key_gap_h > 0)"
                    .to_string(),
            );
        }
        if let Some(v) = &file.vl
            && [
                v.max_conf,
                v.hand_min_h,
                v.hand_color_frac,
                v.overlap,
                v.pad_h,
            ]
            .iter()
            .any(|x| !x.is_finite() || *x < 0.0)
        {
            problems.push("[vl] 값은 0 이상".to_string());
        }
        if let Some(p) = &file.ink_phone {
            if file.ink.is_none() {
                problems.push("[ink_phone]에는 [ink]가 필요함".to_string());
            }
            if p.keys.iter().all(|k| k.trim().is_empty())
                || !p.width_h.is_finite()
                || p.width_h <= 0.0
                || !(0.0..=1.0).contains(&p.sure_conf)
                || p.safe_min_digits > p.safe_max_digits
            {
                problems.push(
                    "[ink_phone] 키 1개 이상, width_h > 0, sure_conf 0~1, safe_min_digits ≤ safe_max_digits".to_string(),
                );
            }
        }
        if file.policy.propagate_min_chars == 0 {
            problems.push("propagate_min_chars는 1 이상".to_string());
        }
        // 트리거 제외 낱말: 트리거를 품지 않으면 쓸모없고, 트리거와 같으면 그 트리거를 통째로 끈다
        for x in &file.slm.trigger_exclude {
            if file.slm.triggers.iter().any(|t| t == x) {
                problems.push(format!("trigger_exclude `{x}`: 트리거와 같음"));
            } else if !file
                .slm
                .triggers
                .iter()
                .any(|t| !t.is_empty() && x.contains(t.as_str()))
            {
                problems.push(format!("trigger_exclude `{x}`: 트리거를 품지 않음"));
            }
        }
        for (name, list) in [
            ("section_titles", &file.slm.section_titles),
            ("section_exclude", &file.slm.section_exclude),
        ] {
            for x in list {
                if x.is_empty() || x.chars().any(char::is_whitespace) {
                    problems.push(format!(
                        "{name} `{x}`: 비었거나 공백이 있음 (공백 없이 적는다)"
                    ));
                }
            }
        }
        for k in ["worker", "employer", "guardian", "unknown"] {
            if !file.policy.signature.contains_key(k) {
                problems.push(format!("서명란 정책에 `{k}` 없음"));
            }
        }
        let mut patterns = Vec::new();
        for p in &file.pattern {
            // 유니코드 클래스 금지 (전각 숫자 등까지 맞음) → [0-9] 같은 ASCII 클래스만
            if p.regex.contains("\\d") || p.regex.contains("\\w") {
                problems.push(format!("`{}`: \\d·\\w 금지", p.id));
            }
            match Regex::new(&p.regex) {
                Ok(regex) => {
                    if let Some(g) = &p.group
                        && !regex.capture_names().flatten().any(|n| n == g)
                    {
                        problems.push(format!("`{}`: 캡처 그룹 `{g}` 없음", p.id));
                    }
                    patterns.push(Pattern {
                        def: p.clone(),
                        regex,
                    });
                }
                Err(e) => problems.push(format!("`{}`: 정규식 오류 {e}", p.id)),
            }
        }
        if !problems.is_empty() {
            return Err(PackError::Rejected(problems));
        }
        Ok(RulePack {
            context_scope: file.context_scope,
            context_ignore_case: file.context_ignore_case,
            context_key_line_max_chars: file.context_key_line_max_chars,
            meta: file.meta,
            patterns,
            name_filter: file.name_filter,
            fields: file.fields,
            slm: file.slm,
            signature: file.signature,
            mask: file.mask,
            ink: file.ink,
            vl: file.vl,
            ink_phone: file.ink_phone,
            policy: file.policy,
        })
    }

    /// 이름으로 잡았지만 양식 고정 문구인가 (공백 무시), 또는 한 글자씩 띄어 쓴 문구인가 (예: "근 무 장 소")
    pub fn is_not_a_name(&self, text: &str) -> bool {
        let core: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        if core.chars().count() < 2 {
            return true;
        }
        let words: Vec<&str> = text.split_whitespace().collect();
        let spaced = words.len() >= 2 && words.iter().all(|w| w.chars().count() == 1);
        spaced || self.name_filter.stopwords.contains(&core)
    }

    /// 회사·기관 이름인가 (팩 `[name_filter] org_suffixes`의 낱말로 끝남, 공백 무시)
    pub fn is_org_name(&self, text: &str) -> bool {
        let core: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        self.name_filter
            .org_suffixes
            .iter()
            .any(|s| !s.is_empty() && core.ends_with(s.as_str()) && core.len() > s.len())
    }

    /// 이름 키 옆에서 규칙이 이름으로 잡았지만 이름이 아닌가. `next` = 그 글 바로 뒤의 글자 (공백이면 `None`).
    ///
    /// 키 옆의 값은 이름일 가능성이 높아서 NER 이름([`RulePack::is_not_a_ner_name`])보다 느슨하게 본다 —
    /// 드문 성·한글로 적은 외국 이름을 놓치지 않게 성 검사는 하지 않고, 이름이 아닌 것이 분명할 때만 거른다:
    /// - 회사·기관 이름 ("한빛건설")
    /// - 한글 낱말이 잡은 글 뒤로 더 이어진다 ("주민등록" + "번호"). 이름 뒤 조사("홍길동은")는 이어진 것으로 보지 않는다
    pub fn is_not_a_key_name(&self, text: &str, next: Option<char>) -> bool {
        if self.is_not_a_name(text) {
            return true;
        }
        if !self.name_filter.key_shape {
            return false;
        }
        if self.is_org_name(text) {
            return true;
        }
        let cs: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
        let hangul = |c: &char| ('가'..='힣').contains(c);
        if !cs.iter().all(hangul) {
            return false;
        }
        // 뒤로 이어진 한글이 조사·서술어("은", "입니다")의 첫 글자면 이름이 끝난 것이다
        let ends = |c: char| NAME_SUFFIXES.contains(c) || c == '입';
        match next {
            Some(n) if hangul(&n) && !ends(n) => {
                // 네 글자를 다 채워 잡았으면 마지막 글자가 조사일 수 있다 ("홍길동은" + "퇴")
                !(cs.len() == 4 && ends(cs[3]))
            }
            _ => false,
        }
    }

    /// 키 옆에서 잡은 이름 뒤로 문장이 이어지는가 (팩 `key_shape`). `rest` = 잡은 글 바로 뒤부터 그 칸의 끝까지.
    ///
    /// 양식의 안내문이 키로 시작하면 그 뒤 낱말이 이름으로 잡힌다: "성명\t기재방법을 읽고 신중히 기재하여 주시기 바랍니다"의
    /// "기재방법", "로마자성명은여권을처음 신청하거나…"의 "은여권을". 이름 칸은 이름 뒤에 조사를 붙여 긴 글을 잇지 않는다.
    /// 잡은 글 바로 뒤가 조사이거나(네 글자를 다 채웠으면 마지막 글자가 조사) 그 뒤로 같은 칸에 한글이
    /// [`SENTENCE_MIN_HANGUL`]자 이상 이어지면 문장으로 본다
    pub fn key_name_in_sentence(&self, text: &str, rest: &[char]) -> bool {
        if !self.name_filter.key_shape {
            return false;
        }
        let hangul = |c: &char| ('가'..='힣').contains(c);
        let cs: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
        if cs.is_empty() || !cs.iter().all(hangul) {
            return false;
        }
        let josa = |c: char| NAME_SUFFIXES.contains(c);
        let glued = rest.first().copied();
        let starts = glued.is_some_and(josa)
            || (cs.len() == 4 && josa(cs[3]) && glued.is_some_and(|c| hangul(&c)));
        // 키에 "임" + 조사가 붙으면 서술어다 ("대표자임을 증명하는 서류")
        let copula = cs.len() == 2 && cs[0] == '임' && josa(cs[1]);
        (starts || copula) && rest.iter().filter(|c| hangul(c)).count() >= SENTENCE_MIN_HANGUL
    }

    /// NER 이름 탐지 `[start, end)`를 칸 단위로 다듬는다 (팩 `ner_cells`, 꺼져 있으면 그대로 하나).
    ///
    /// 법령 서식 30쪽 채점(2026-11-27)에서 NER 이름 사각형이 키를 덮거나("성명노민호\t노민호", "성\t명\t이진훈")
    /// 양식의 나열 글을 가렸다("훼손·오손[ ]", "결혼,문가 등", "[ ]최종진단", "(서인)"):
    /// - 탭·줄바꿈에서 나눠 칸마다 따로 본다. 다른 칸이 있으면 한 글자 칸은 버린다
    /// - 칸이 이름 키로 시작하면 키를 뗀다
    /// - 칸의 바로 앞이 `( , · [ ] / < >`이거나 바로 뒤가 `, · [ ] / < >`이면 나열 글이라 버린다
    pub fn ner_name_cells(&self, chars: &[char], start: usize, end: usize) -> Vec<(usize, usize)> {
        let end = end.min(chars.len());
        if !self.name_filter.ner_cells || start >= end {
            return vec![(start, end)];
        }
        let mut cells: Vec<(usize, usize)> = Vec::new();
        let mut s = start;
        for i in start..=end {
            if i == end || chars[i] == '\t' || chars[i] == '\n' {
                let (mut a, mut b) = (s, i);
                while a < b && chars[a].is_whitespace() {
                    a += 1;
                }
                while b > a && chars[b - 1].is_whitespace() {
                    b -= 1;
                }
                if a < b {
                    cells.push((a, b));
                }
                s = i + 1;
            }
        }
        // 칸 안의 괄호 덧말("성명(※ 세대주가 신고할 때에는 작성하지 않습니다) 박현호")은 빼고 괄호 밖 조각만 본다
        let mut parts: Vec<(usize, usize)> = Vec::new();
        for (a, b) in cells {
            let mut s = a;
            let mut i = a;
            while i < b {
                if matches!(chars[i], '(' | '（') {
                    let close = chars[i + 1..b]
                        .iter()
                        .position(|c| matches!(c, ')' | '）'));
                    if let Some(n) = close {
                        parts.push((s, i));
                        i += n + 2;
                        s = i;
                        continue;
                    }
                }
                i += 1;
            }
            parts.push((s, b));
        }
        let cells: Vec<(usize, usize)> = parts
            .into_iter()
            .filter_map(|(mut a, mut b)| {
                while a < b && chars[a].is_whitespace() {
                    a += 1;
                }
                while b > a && chars[b - 1].is_whitespace() {
                    b -= 1;
                }
                (a < b).then_some((a, b))
            })
            .collect();
        let many = cells.len() > 1;
        let keys: Vec<Vec<char>> = self
            .fields
            .keys
            .iter()
            .filter(|k| k.label == Label::Name)
            .map(|k| k.key.chars().filter(|c| !c.is_whitespace()).collect())
            .collect();
        cells
            .into_iter()
            .filter_map(|(mut a, b)| {
                // 칸 앞의 이름 키 떼기 (가장 긴 키부터, 키 안의 빈칸은 무시)
                let mut best = 0;
                let mut only_key = false;
                for k in &keys {
                    let (mut i, mut j) = (a, 0);
                    while i < b && j < k.len() {
                        if chars[i].is_whitespace() {
                            i += 1;
                        } else if chars[i] == k[j] {
                            i += 1;
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    if j == k.len() && i - a > best && b - i >= 2 {
                        best = i - a;
                    }
                    // 조각이 키 그 자체다 ("성명")
                    only_key |= j == k.len() && chars[i..b].iter().all(|c| c.is_whitespace());
                }
                if only_key {
                    return None;
                }
                let stripped = best > 0;
                a += best;
                while a < b && (chars[a].is_whitespace() || chars[a] == ':' || chars[a] == '：') {
                    a += 1;
                }
                let n = chars[a..b].iter().filter(|c| !c.is_whitespace()).count();
                if n == 0 || (many && n < 2) {
                    return None;
                }
                let left = if stripped || a == 0 {
                    None
                } else {
                    Some(chars[a - 1])
                };
                let right = chars.get(b).copied();
                // 괄호 덧말 바로 뒤의 조각은 덧말이 떨어져 나간 자리라 앞 글자를 보지 않는다
                let left = left.filter(|c| !matches!(c, ')' | '）'));
                if left.is_some_and(|c| "(,·[]/<>".contains(c))
                    || right.is_some_and(|c| ",·[]/<>".contains(c))
                {
                    return None;
                }
                Some((a, b))
            })
            .collect()
    }

    /// NER 주소 탐지 `[start, end)`의 끝을 다듬는다 (팩 `ner_cells`): 탭·줄바꿈으로 나뉜 마지막 칸에 한글이 있는데
    /// 행정구역·도로 글자가 없으면 옆 칸의 다른 글이다 ("…왕림길 153\t없이6" — 사진 안내문 "배경 없이 6개월 내에").
    /// 숫자만 있는 칸("117")은 번지일 수 있어 둔다
    pub fn ner_address_end(&self, chars: &[char], start: usize, end: usize) -> usize {
        let mut end = end.min(chars.len());
        if !self.name_filter.ner_cells {
            return end;
        }
        let hangul = |c: &char| ('가'..='힣').contains(c);
        while let Some(k) = chars[start..end]
            .iter()
            .rposition(|c| *c == '\t' || *c == '\n')
        {
            let cell = &chars[start + k + 1..end];
            let foreign = cell.iter().any(hangul)
                && !cell.iter().any(|c| ADDRESS_MARKS.contains(*c));
            if !foreign && cell.iter().any(|c| !c.is_whitespace()) {
                break;
            }
            end = start + k;
        }
        // 주소 바로 뒤의 괄호 덧말("(신림동, 한빛타운아파트)")까지 넣는다. 규칙 주소는 정규식이 이 꼬리를 잡지만
        // NER 주소에는 없다 (dev2_s45 s45_0033: OCR이 쉼표를 ":"로 읽어 규칙이 앞부분만 잡고, 괄호가 드러남).
        // 숫자가 넷 이상 든 괄호("(전화: 010-…)")는 주소 덧말이 아니다
        let mut p = end;
        while p < chars.len() && chars[p] == ' ' {
            p += 1;
        }
        if matches!(chars.get(p), Some('(' | '（')) {
            let close = chars[p + 1..]
                .iter()
                .take(40)
                .position(|c| matches!(c, ')' | '）' | '\t' | '\n'));
            if let Some(n) = close {
                let inner = &chars[p + 1..p + 1 + n];
                if matches!(chars[p + 1 + n], ')' | '）')
                    && inner.iter().filter(|c| c.is_ascii_digit()).count() < 4
                    && inner.iter().any(|c| ('가'..='힣').contains(c))
                {
                    end = p + n + 2;
                }
            }
        }
        end
    }

    /// NER 이름에 체크 칸 기호가 섞였는가 (팩 `ner_cells`).
    /// 흐리게 읽힌 줄의 이름은 모양으로 거르지 않지만, 이런 글은 이름일 수 없다 ("기타[]", "[√]").
    /// 거르기 낱말이 한 토막으로 든 글("성명 김○○")까지 버리면 흐린 줄의 이름을 놓친다
    pub fn is_ner_name_junk(&self, text: &str) -> bool {
        self.name_filter.ner_cells
            && text.contains(['[', ']', '√', '□', '☑'])
    }

    /// NER이 주소로 잡았지만 주소가 아닌가 (팩 `ner_cells`): 행정구역·도로 글자(시·군·구·읍·면·동·로·길·리·도)가
    /// 둘이 안 되면 주소가 아니다 (운전면허 재발급 신청서의 안내문 "없이6개월 내에 촬영한것"이 주소로 잡힘)
    pub fn is_not_a_ner_address(&self, text: &str) -> bool {
        self.name_filter.ner_cells && text.chars().filter(|c| ADDRESS_MARKS.contains(*c)).count() < 2
    }

    /// NER이 이름으로 잡았지만 이름이 아닌가. `next` = 그 글 바로 뒤의 글자 (공백이면 `None`).
    ///
    /// NER은 인쇄된 양식 글의 조각("아니오", "별표", "백상(지)", "정수(리까지)", "YY.M.")을 이름으로 잡는다
    /// (2026-11-26, 법령 서식 세트 `law_forms_s4`에서 값과 안 겹치는 NER 이름 264건). 키가 앞에 있는 규칙 탐지와 달리
    /// NER 이름은 문맥이 없어서, [`RulePack::is_not_a_name`]에 더해 팩 `[name_filter] ner_shape`이면 모양으로 거른다:
    /// - 한글만으로 된 네 글자 이하인데 흔한 성으로 시작하지 않는다
    /// - 한글 두 글자인데 바로 뒤에 조사가 아닌 한글이 붙어 있다 (긴 낱말의 앞부분)
    /// - 로마자·기호만인데 글자가 셋이 안 되거나 글자·붙임표 말고 다른 것이 섞였다
    ///
    /// 한글과 로마자·숫자가 섞인 글은 손글씨 이름을 잘못 읽은 것일 수 있어 거르지 않는다 ("비H명진")
    pub fn is_not_a_ner_name(&self, text: &str, next: Option<char>) -> bool {
        if self.is_not_a_name(text) {
            return true;
        }
        if self.name_filter.ner_shape && self.is_org_name(text) {
            return true;
        }
        if !self.name_filter.ner_shape {
            return false;
        }
        let cs: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
        let hangul = |c: &char| ('가'..='힣').contains(c);
        if cs.iter().all(hangul) {
            let core: String = cs.iter().collect();
            let surname = SURNAMES.contains(cs[0]) || SURNAMES2.iter().any(|s| core.starts_with(s));
            let inside_word =
                cs.len() == 2 && next.is_some_and(|n| hangul(&n) && !NAME_SUFFIXES.contains(n));
            return (cs.len() <= 4 && !surname) || inside_word;
        }
        if cs.iter().all(char::is_ascii) {
            let letters = cs.iter().filter(|c| c.is_ascii_alphabetic()).count();
            return letters < 3 || cs.iter().any(|c| !(c.is_ascii_alphabetic() || *c == '-'));
        }
        false
    }

    /// 팩 이름-버전 (실행 기록용, 예: `kr-contract-0.1.0`)
    pub fn id(&self) -> String {
        format!("{}-{}", self.meta.name, self.meta.version)
    }

    /// 이 라벨을 가리는가
    pub fn masks(&self, label: Label) -> bool {
        Label::ALWAYS_MASKED.contains(&label) || !self.policy.off.contains(&label)
    }

    /// 이 라벨의 값을 문서 안 다른 위치로 전파하는가
    pub fn propagates(&self, label: Label) -> bool {
        Label::ALWAYS_MASKED.contains(&label) || !self.policy.no_propagate.contains(&label)
    }

    /// 이 라벨의 전파를 문맥 있는 줄로만 허용하는가
    pub fn propagates_only_with_context(&self, label: Label) -> bool {
        self.policy.propagate_need_context.contains(&label)
    }

    /// 이 소속의 서명란을 가리는가 (모르면 unknown 정책)
    pub fn masks_signature(&self, owner: &str) -> bool {
        self.policy
            .signature
            .get(owner)
            .or_else(|| self.policy.signature.get("unknown"))
            .copied()
            .unwrap_or(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// assets/rulepacks/의 모든 팩 (새 버전 팩도 같은 검사를 받는다)
    fn all_packs() -> Vec<std::path::PathBuf> {
        let mut v: Vec<_> = std::fs::read_dir(root().join("assets/rulepacks"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "toml"))
            .collect();
        v.sort();
        assert!(!v.is_empty());
        v
    }

    fn default_src() -> String {
        std::fs::read_to_string(root().join(DEFAULT_PACK)).unwrap()
    }

    /// 기본 팩 TOML을 구조로 고친 뒤 다시 읽는다 (글자 그대로 바꾸지 않음)
    fn parse_edited(edit: impl FnOnce(&mut toml::Table)) -> Result<RulePack, PackError> {
        let mut t: toml::Table = toml::from_str(&default_src()).unwrap();
        edit(&mut t);
        RulePack::parse(&toml::to_string(&t).unwrap())
    }

    fn table<'a>(t: &'a mut toml::Table, k: &str) -> &'a mut toml::Table {
        t.get_mut(k).and_then(toml::Value::as_table_mut).unwrap()
    }

    fn first_pattern(t: &mut toml::Table) -> &mut toml::Table {
        t.get_mut("pattern")
            .and_then(toml::Value::as_array_mut)
            .and_then(|a| a.first_mut())
            .and_then(toml::Value::as_table_mut)
            .unwrap()
    }

    #[test]
    fn every_pack_loads_and_policy_matches_file() {
        for path in all_packs() {
            let p = RulePack::load(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let name = path.display();
            assert!(!p.patterns.is_empty(), "{name}");
            // 불러온 정책 값과 masks()가 일치
            for l in &p.policy.off {
                assert!(!p.masks(*l), "{name}: {l:?}");
            }
            for l in Label::ALWAYS_MASKED {
                assert!(p.masks(l), "{name}: {l:?}");
            }
            for (owner, on) in &p.policy.signature {
                assert_eq!(p.masks_signature(owner), *on, "{name}: {owner}");
            }
            // 필드·빈 값 키는 비지 않고 겹치지 않음
            let mut keys: Vec<&str> = p.fields.keys.iter().map(|k| k.key.as_str()).collect();
            assert!(keys.iter().all(|k| !k.trim().is_empty()), "{name}");
            keys.sort_unstable();
            let n = keys.len();
            keys.dedup();
            assert_eq!(keys.len(), n, "{name}: 필드 키 중복");
        }
    }

    #[test]
    fn rejects_trigger_exclude_that_equals_or_misses_a_trigger() {
        let with = |words: &[&str]| {
            let words: Vec<toml::Value> = words.iter().map(|w| toml::Value::from(*w)).collect();
            parse_edited(|t| {
                table(t, "slm").insert("trigger_exclude".into(), toml::Value::Array(words));
            })
        };
        assert!(with(&["분쟁의", "정당한"]).is_ok());
        let err = with(&["쟁의"]).unwrap_err().to_string();
        assert!(err.contains("트리거와 같음"), "{err}");
        let err = with(&["손해배상"]).unwrap_err().to_string();
        assert!(err.contains("트리거를 품지 않음"), "{err}");
    }

    #[test]
    fn rejects_section_title_with_whitespace() {
        let with = |words: &[&str]| {
            let words: Vec<toml::Value> = words.iter().map(|w| toml::Value::from(*w)).collect();
            parse_edited(|t| {
                table(t, "slm").insert("section_titles".into(), toml::Value::Array(words));
            })
        };
        assert!(with(&["기타", "기타사항"]).is_ok());
        assert!(with(&[]).is_ok());
        for bad in ["기 타", ""] {
            let err = with(&[bad]).unwrap_err().to_string();
            assert!(err.contains("section_titles"), "{err}");
        }
        let err = parse_edited(|t| {
            table(t, "slm").insert(
                "section_exclude".into(),
                toml::Value::Array(vec![toml::Value::from("특약 서")]),
            );
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("section_exclude"), "{err}");
    }

    #[test]
    fn rejects_pack_that_turns_off_unique_identifiers() {
        for l in Label::ALWAYS_MASKED {
            let err = parse_edited(|t| {
                let off = table(t, "policy")
                    .entry("off")
                    .or_insert_with(|| toml::Value::Array(vec![]));
                off.as_array_mut()
                    .unwrap()
                    .push(toml::Value::try_from(l).unwrap());
            })
            .unwrap_err()
            .to_string();
            assert!(err.contains("끌 수 없음"), "{l:?}: {err}");
        }
    }

    #[test]
    fn rejects_no_propagate_on_unique_identifiers_and_zero_min() {
        for l in Label::ALWAYS_MASKED {
            let err = parse_edited(|t| {
                table(t, "policy").insert(
                    "no_propagate".into(),
                    toml::Value::Array(vec![toml::Value::try_from(l).unwrap()]),
                );
            })
            .unwrap_err()
            .to_string();
            assert!(err.contains("전파를 끌 수 없음"), "{l:?}: {err}");
        }
        let r = parse_edited(|t| {
            table(t, "policy").insert("propagate_min_chars".into(), 0.into());
        });
        assert!(r.is_err());
    }

    #[test]
    fn context_scope_is_required_and_checked() {
        let r = parse_edited(|t| {
            t.remove("context_scope");
        });
        assert!(r.is_err());
        let r = parse_edited(|t| {
            t.insert("context_scope".into(), "line".into());
        });
        assert!(r.is_err());
        let p = parse_edited(|t| {
            t.insert("context_scope".into(), "chars".into());
            t.insert("context_key_line_max_chars".into(), 0.into());
        })
        .unwrap();
        assert_eq!(p.context_scope, ContextScope::Chars);
    }

    #[test]
    fn pack_versions_keep_their_settings() {
        // 0.1.0은 이전 동작 그대로 (chars, 대소문자 구분, 키 줄 없음, 전파 3글자·제한 없음)
        let p1 = RulePack::load(&root().join("assets/rulepacks/kr-contract-0.1.0.toml")).unwrap();
        assert_eq!(p1.context_scope, ContextScope::Chars);
        assert!(!p1.context_ignore_case);
        assert_eq!(p1.context_key_line_max_chars, 0);
        assert_eq!(p1.policy.propagate_min_chars, 3);
        assert!(p1.policy.no_propagate.is_empty());
        assert!(p1.policy.propagate_need_context.is_empty());
        // 0.2.0(기본): sentence·전파 제한을 시험한 뒤 chars + 제한 없는 전파로 되돌림 (ISSUE-009, 2026-11-14)
        let p2 = RulePack::load(&root().join(DEFAULT_PACK)).unwrap();
        assert_eq!(p2.meta.version, "0.2.0");
        assert_eq!(p2.context_scope, ContextScope::Chars);
        assert!(!p2.context_ignore_case);
        assert_eq!(p2.context_key_line_max_chars, 0);
        assert_eq!(p2.policy.propagate_min_chars, 3);
        assert!(p2.propagates(Label::Salary));
        assert!(!p2.propagates_only_with_context(Label::Salary));
        assert!(p2.masks(Label::Salary));
    }

    #[test]
    fn sentence_trial_settings_load() {
        // 시험 설정(sentence + 대소문자 무시 + 키 줄 + SALARY 문맥 줄 전파)도 팩으로 받아들여짐
        let p = parse_edited(|t| {
            t.insert("context_scope".into(), "sentence".into());
            t.insert("context_ignore_case".into(), true.into());
            t.insert("context_key_line_max_chars".into(), 40.into());
            table(t, "policy").insert(
                "propagate_need_context".into(),
                toml::Value::Array(vec![toml::Value::try_from(Label::Salary).unwrap()]),
            );
        })
        .unwrap();
        assert_eq!(p.context_scope, ContextScope::Sentence);
        assert!(p.propagates(Label::Salary));
        assert!(p.propagates_only_with_context(Label::Salary));
        assert!(!p.propagates_only_with_context(Label::Rrn));
    }

    #[test]
    fn rejects_bad_propagate_need_context() {
        let set = |t: &mut toml::Table, l: Label| {
            table(t, "policy").insert(
                "propagate_need_context".into(),
                toml::Value::Array(vec![toml::Value::try_from(l).unwrap()]),
            );
        };
        for l in Label::ALWAYS_MASKED {
            let err = parse_edited(|t| set(t, l)).unwrap_err().to_string();
            assert!(err.contains("전파를 제한할 수 없음"), "{l:?}: {err}");
        }
        // need_context 있는 패턴이 없는 라벨
        let err = parse_edited(|t| set(t, Label::Email))
            .unwrap_err()
            .to_string();
        assert!(err.contains("need_context가 있는 패턴 없음"), "{err}");
        // no_propagate와 겹침
        let err = parse_edited(|t| {
            set(t, Label::Salary);
            table(t, "policy").insert(
                "no_propagate".into(),
                toml::Value::Array(vec![toml::Value::try_from(Label::Salary).unwrap()]),
            );
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("함께 있음"), "{err}");
        // 키 줄은 sentence에서만
        let err = parse_edited(|t| {
            t.insert("context_scope".into(), "chars".into());
            t.insert("context_key_line_max_chars".into(), 40.into());
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("sentence 범위에서만"), "{err}");
    }

    #[test]
    fn rejects_unicode_classes_and_bad_groups() {
        for bad in [r"\d{6}", r"[0-9]\w"] {
            let r = parse_edited(|t| {
                first_pattern(t).insert("regex".into(), bad.into());
            });
            assert!(r.is_err(), "{bad}");
        }
        let r = parse_edited(|t| {
            first_pattern(t).insert("group".into(), "없는그룹".into());
        });
        assert!(r.unwrap_err().to_string().contains("캡처 그룹"));
    }

    #[test]
    fn rejects_unknown_validator_on_load() {
        for name in ["nope", "Date", "birth_date"] {
            let r = parse_edited(|t| {
                first_pattern(t).insert("validator".into(), name.into());
            });
            assert!(r.is_err(), "{name}");
        }
        for (name, v) in [
            ("not_all_same", Validator::NotAllSame),
            ("date", Validator::Date),
        ] {
            let p = parse_edited(|t| {
                first_pattern(t).insert("validator".into(), name.into());
            })
            .unwrap();
            assert_eq!(p.patterns[0].def.validator, Some(v));
        }
    }

    #[test]
    fn rejects_missing_signature_policy_and_unlabeled_field_key() {
        let r = parse_edited(|t| {
            let sig = table(table(t, "policy"), "signature");
            sig.remove("worker");
        });
        assert!(r.unwrap_err().to_string().contains("worker"));
        // 라벨 없는 옛 형식 키(문자열)는 거부
        let r = parse_edited(|t| {
            table(t, "fields").insert("keys".into(), toml::Value::Array(vec!["성명".into()]));
        });
        assert!(r.is_err());
    }

    /// 0.3.0 (채점 30쪽 반영): NER 이름·주소를 칸 단위로 다듬고, 안내문 속 낱말은 이름으로 보지 않는다
    #[test]
    fn pack_030_ner_cells_and_sentences() {
        let p = RulePack::load(&root().join("assets/rulepacks/kr-contract-0.3.0.toml")).unwrap();
        let cells = |text: &str, s: usize, e: usize| -> Vec<String> {
            let cs: Vec<char> = text.chars().collect();
            p.ner_name_cells(&cs, s, e)
                .into_iter()
                .map(|(a, b)| cs[a..b].iter().collect())
                .collect()
        };
        let n = |t: &str| t.chars().count();
        // 키가 붙은 칸은 키를 떼고, 탭을 넘은 탐지는 칸마다 나눈다. 한 글자 칸은 버린다
        let t = "성명노민호\t노민호\t(서명";
        assert_eq!(cells(t, 0, 9), ["노민호", "노민호"]);
        let t = "성\t명\t이진훈\t기관";
        assert_eq!(cells(t, 0, 7), ["이진훈"]);
        // 괄호 덧말은 빼고 괄호 밖만
        let t = "성명(※ 세대주가 신고할 때에는 작성하지 않습니다) 박현호";
        assert_eq!(cells(t, 0, n(t)), ["박현호"]);
        // 나열 글 사이에 있는 것은 버린다
        let t = "훼손·오손[√]\t기타";
        assert!(cells(t, 3, 5).is_empty());
        let t = "거수,결혼,문가 등)";
        assert!(cells(t, 6, 8).is_empty());
        let t = "[√]최종진단\t";
        assert!(cells(t, 3, 7).is_empty());
        // 칸에 혼자 있는 이름은 그대로
        let t = "신고인\t김현연(서명 또는 인)";
        assert_eq!(cells(t, 4, 7), ["김현연"]);

        // 키 뒤 낱말에 조사가 붙고 같은 칸에 글이 길게 이어지면 안내문이다
        let rest = |s: &str| s.chars().collect::<Vec<char>>();
        assert!(p.key_name_in_sentence("기재방법", &rest("을 읽고 신중히 기재하여 주시기 바랍니다.")));
        assert!(p.key_name_in_sentence("은여권을", &rest("처음 신청하거나기존의로마자성명을")));
        assert!(!p.key_name_in_sentence("홍길동", &rest("")));
        assert!(!p.key_name_in_sentence("홍길동", &rest("은 갑")));
        assert!(!p.key_name_in_sentence("홍길동", &rest(" (서명 또는 인)")));
        // 키 + "임을"은 서술어다. 뒤에 글이 이어지지 않으면 이름일 수 있다
        assert!(p.key_name_in_sentence("임을", &rest(" 증명하는 서류(같은 순위의 유족 중")));
        assert!(!p.key_name_in_sentence("임을", &rest("")));

        // NER이 칸 이름부터 잡은 탐지는 칸 이름 뒤에서 시작한다
        let after = |t: &str, s: usize, l: Label| -> String {
            let cs: Vec<char> = t.chars().collect();
            cs[p.after_key(&cs, s, cs.len(), l)..].iter().collect()
        };
        assert_eq!(after("주소서울서초구 동광로 135", 0, Label::Address), "서울서초구 동광로 135");
        assert_eq!(after("주\t소울산 남구남중로67-9", 0, Label::Address), "울산 남구남중로67-9");
        // 칸 이름이 탐지 시작에 걸쳐 있을 때: 앞 조각이 칸에 혼자 있어야 뗀다
        assert_eq!(after("⑦성\t명박은영", 3, Label::Name), "박은영");
        assert_eq!(after("작성\t명재현", 3, Label::Name), "명재현");
        assert_eq!(after("서울 중구 청구로 136", 0, Label::Address), "서울 중구 청구로 136");
        // 값 앞의 글이 칸 이름으로 끝나는가 (가장 긴 칸 이름의 첫 글자 위치)
        let ks = |t: &str, pos: usize| p.key_start(&t.chars().collect::<Vec<char>>(), pos);
        assert_eq!(ks("휴대전화 번호010-2635-1071", 7), Some(0));
        assert_eq!(ks("⑦성\t명박은영", 4), Some(1));
        assert_eq!(ks("대표이사이민준", 5), None);
        assert_eq!(ks("앞줄 성명\n홍길동", 6), None);

        // NER 주소: 옆 칸의 다른 글은 떼고, 번지만 든 칸은 둔다
        let t = "충청남도 천안시 서북구 성환읍 왕림길 153\t없이6개월";
        let cs: Vec<char> = t.chars().collect();
        let end = p.ner_address_end(&cs, 0, cs.len() - 2);
        assert_eq!(cs[..end].iter().collect::<String>(), "충청남도 천안시 서북구 성환읍 왕림길 153");
        let t = "충청북도 청주시 흥덕구\t오송읍\t117";
        let cs: Vec<char> = t.chars().collect();
        assert_eq!(p.ner_address_end(&cs, 0, cs.len()), cs.len());
        assert!(p.is_not_a_ner_address("없이6개월 내에"));
        assert!(!p.is_not_a_ner_address("서울 마포구 방울내로 78"));
    }

    #[test]
    fn pack_030_landline_rule_is_off_by_default() {
        let p = RulePack::load(&root().join("assets/rulepacks/kr-contract-0.3.0.toml")).unwrap();
        assert!(p.patterns.iter().any(|x| x.def.id == "landline"));
        assert!(p.policy.off_patterns.iter().any(|x| x == "landline"));
    }

    #[test]
    fn pack_030_policy_and_key_names() {
        let p = RulePack::load(&root().join("assets/rulepacks/kr-contract-0.3.0.toml")).unwrap();
        assert_eq!(p.meta.version, "0.3.0");
        // 정책: 사업자등록번호·민감정보는 안 가림, 급여는 가림, 사업주 서명도 가림
        for l in [Label::BizNo, Label::Health, Label::Union, Label::Criminal, Label::Religion, Label::Political] {
            assert!(!p.masks(l), "{l:?}");
        }
        assert!(p.masks(Label::Salary) && p.masks(Label::Name));
        assert!(p.masks_signature("employer"));
        assert!(p.fields.strict && p.policy.propagate_digit_boundary && p.policy.no_propagate_ner);
        // 키 옆 이름: 긴 낱말의 앞부분·회사 이름·관계 낱말은 버림
        for (text, next) in [
            ("주민등록", Some('번')),
            ("사업장등", Some('록')),
            ("한빛건설", None),
            ("새봄약국", None),
            ("배우자", None),
            ("자녀", None),
        ] {
            assert!(p.is_not_a_key_name(text, next), "{text}");
        }
        // 이름: 성 검사를 하지 않는다 (드문 성·외국 이름), 뒤에 조사·서술어가 붙어도 이름
        for (text, next) in [
            ("홍길동", None),
            ("홍길동", Some('은')),
            ("홍길동", Some('입')),
            ("홍길동은", Some('퇴')),
            ("응우옌반", None),
            ("늘해", None),
        ] {
            assert!(!p.is_not_a_key_name(text, next), "{text}");
        }
        // 0.2.0은 예전 그대로 (모양으로 거르지 않음)
        let p2 = RulePack::load(&root().join("assets/rulepacks/kr-contract-0.2.0.toml")).unwrap();
        assert!(!p2.is_not_a_key_name("한빛건설", None));
        assert!(!p2.fields.strict && p2.masks(Label::BizNo) && !p2.masks_signature("employer"));
    }

    #[test]
    fn ner_names_are_filtered_by_shape() {
        let p = RulePack::load(&root().join(DEFAULT_PACK)).unwrap();
        assert!(p.name_filter.ner_shape);
        // 인쇄된 양식 글의 조각
        for (text, next) in [
            ("아니오", None),
            ("별표", None),
            ("약호", None),
            ("중질지", None),
            ("백상", Some('지')),
            ("정수", Some('리')),
            ("Ko", None),
            ("YY.M.", None),
        ] {
            assert!(p.is_not_a_ner_name(text, next), "{text}");
        }
        // 이름: 흔한 성으로 시작, 두 글자 성, 뒤에 조사, 로마자, 잘못 읽은 손글씨
        for (text, next) in [
            ("홍길동", None),
            ("남궁민수", None),
            ("정수", Some('는')),
            ("정수", None),
            ("KIM", None),
            ("Hong Gil-dong", None),
            ("비H명진", None),
            ("성명김현연", None),
        ] {
            assert!(!p.is_not_a_ner_name(text, next), "{text}");
        }
    }
}
