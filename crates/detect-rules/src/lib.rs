//! 규칙 팩 탐지 (PLAN.md 9단계, 실험 E1): 정규화 → 정규식 → 문맥 키워드 → 검증기 → 원문 위치
//!
//! - 정규식은 정규화 텍스트(`pii_core::Normalized`)에 적용하고, 결과는 대응표로 원문 글자 위치로 되돌린다
//! - `regex`는 바이트 오프셋을 주므로 글자 오프셋으로 바꾼다 (CLAUDE.md 오프셋 규칙)
//! - 검증기는 앱에 내장 (팩은 이름만). 고유식별정보 13자리는 생년월일·성별코드가 유효하면 마스킹 (체크섬 무관 — 2020.10 이후형).
//!   가림 문자가 섞인 13자리는 보이는 앞자리를 `date` 검증기와 같은 로직([`date`])으로 검사
//! - 문맥 키워드 범위는 팩의 `context_scope`: `chars`(앞쪽 `window` 글자) 또는 `sentence`(같은 구간 — need는 앞뒤,
//!   deny는 값 앞쪽만, 숫자 없는 짧은 윗줄은 키 줄로 앞쪽에 더함). 구간은 [`TextKind`]로 나눈다 —
//!   텍스트 문서는 탭·줄바꿈·문장 끝, OCR 쪽 텍스트는 탭·줄바꿈(= OCR 줄). 영문 대소문자 무시는 팩 설정
//! - [`propagate`]: 찾은 값과 같은 문자열을 문서 안에서 모두 가린다 (유출 방지 우선). 최소 길이·제외 라벨·
//!   문맥 줄 제한 라벨은 팩 `[policy]`

pub mod date;

use date::{Ymd, days_in_month, masked_birth_ok, today_kst, validate_birth_date};
use pii_core::{CharOffset, Detection, Detector, Label, Normalized};
use rulepack::{ContextScope, Pattern, RulePack, Validator};

/// 번호를 가릴 때 쓰는 문자 (부분 가림 주민·외국인등록번호). 전각 `＊`·`＃`은 정규화(NFKC)로 반각이 된다
pub const MASK_CHARS: [char; 6] = ['*', 'X', 'x', '●', '○', '#'];

fn is_mask(c: char) -> bool {
    MASK_CHARS.contains(&c)
}

/// 성별코드 → 세기 후보 (가려졌으면 1900·2000년대 둘 다)
fn centuries(g: Option<u32>) -> Option<&'static [u32]> {
    match g {
        Some(1 | 2 | 5 | 6) => Some(&[1900]),
        Some(3 | 4 | 7 | 8) => Some(&[2000]),
        None => Some(&[1900, 2000]),
        _ => None,
    }
}

/// 숫자와 가림 문자가 섞인 13자리: 7번째는 1~8 또는 가림, 보이는 앞자리(연도 두 자리는 보여야 함)가 날짜 검사 통과.
/// 7번째가 5~8이면 FRN, 아니면 RRN
fn validate_id13_masked(c: &[char], today: Ymd) -> Option<Label> {
    let digit = |i: usize| c[i].to_digit(10);
    let g = digit(6);
    let cent = centuries(g)?;
    let yy = digit(0)? * 10 + digit(1)?;
    let cell = |i: usize| [digit(i), digit(i + 1)];
    if !masked_birth_ok(yy, cent, cell(2), cell(4), today) {
        return None;
    }
    Some(if g.is_some_and(|g| (5..=8).contains(&g)) {
        Label::Frn
    } else {
        Label::Rrn
    })
}

/// 주민·외국인등록번호 13자리 → RRN/FRN, 아니면 None.
/// 가림 문자([`MASK_CHARS`])가 섞이면 [`validate_id13_masked`] (날짜 검사는 `date` 검증기와 같은 로직)
pub fn validate_id13(v: &str) -> Option<Label> {
    validate_id13_at(v, today_kst())
}

pub fn validate_id13_at(v: &str, today: Ymd) -> Option<Label> {
    let c: Vec<char> = v
        .chars()
        .filter(|c| c.is_ascii_digit() || is_mask(*c))
        .collect();
    if c.len() != 13 {
        return None;
    }
    if c.iter().any(|c| is_mask(*c)) {
        return validate_id13_masked(&c, today);
    }
    let d = |i: usize| c[i].to_digit(10).unwrap_or(0);
    let g = d(6);
    let century = match g {
        1 | 2 | 5 | 6 => 1900,
        3 | 4 | 7 | 8 => 2000,
        9 | 0 => 1800,
        _ => return None,
    };
    let (yy, mm, dd) = (d(0) * 10 + d(1), d(2) * 10 + d(3), d(4) * 10 + d(5));
    if mm == 0 || mm > 12 || dd == 0 || dd > days_in_month(century + yy, mm) {
        return None;
    }
    Some(if (5..=8).contains(&g) {
        Label::Frn
    } else {
        Label::Rrn
    })
}

/// 사업자등록번호 체크섬 + 가운데 유형 코드가 개인(01~79, 90~99)이면 BIZ_NO. 법인(81~88 등)은 하드네거티브라 버림
pub fn validate_bizno_individual(v: &str) -> Option<Label> {
    let d: Vec<u32> = v.chars().filter_map(|c| c.to_digit(10)).collect();
    if d.len() != 10 {
        return None;
    }
    const W: [u32; 9] = [1, 3, 7, 1, 3, 7, 1, 3, 5];
    let mut sum: u32 = d[..9].iter().zip(W).map(|(a, w)| a * w).sum();
    sum += d[8] * 5 / 10;
    if (10 - sum % 10) % 10 != d[9] {
        return None;
    }
    let code = d[3] * 10 + d[4];
    ((1..=79).contains(&code) || (90..=99).contains(&code)).then_some(Label::BizNo)
}

/// 운전면허: 지역명이거나 숫자 지역코드 11~28
pub fn validate_license(v: &str) -> Option<Label> {
    let d: Vec<u32> = v.chars().filter_map(|c| c.to_digit(10)).collect();
    let has_name = v.chars().next().is_some_and(|c| ('가'..='힣').contains(&c));
    let ok = if has_name {
        d.len() == 10
    } else {
        d.len() == 12 && (11..=28).contains(&(d[0] * 10 + d[1]))
    };
    ok.then_some(Label::DriverLicense)
}

/// 계좌: 숫자 10~16자리, 휴대전화 모양(01X로 시작 10~11자리)은 아님
pub fn validate_account(v: &str) -> Option<Label> {
    let d: String = v.chars().filter(char::is_ascii_digit).collect();
    let n = d.len();
    let mobile = d.starts_with("01") && (10..=11).contains(&n);
    ((10..=16).contains(&n) && !mobile).then_some(Label::Account)
}

/// 검증기 실행 — 모든 검증기를 빠짐없이 처리 (모르는 이름은 팩을 불러올 때 이미 거부됨)
fn validate(validator: Validator, v: &str, label: Label, today: Ymd) -> Option<Label> {
    match validator {
        Validator::Id13 => validate_id13_at(v, today),
        Validator::Date => validate_birth_date(v, today).then_some(label),
        Validator::BiznoIndividual => validate_bizno_individual(v),
        Validator::License => validate_license(v),
        Validator::Account => validate_account(v),
        Validator::NotAllSame => {
            let mut it = v.chars().filter(char::is_ascii_digit);
            let first = it.next()?;
            it.any(|c| c != first).then_some(label)
        }
    }
}

/// 텍스트 종류 — `sentence` 문맥 범위의 구간을 나누는 방식
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    /// 텍스트 문서: 탭(표 칸)·줄바꿈·문장 끝(`.`·`!`·`?`·`。` 뒤 공백·끝, 단 숫자 사이 `1990. 3.`은 제외)으로 끊음
    Prose,
    /// OCR 쪽 텍스트 (`mask::page_text`): 탭·줄바꿈 = OCR 줄 경계 → 같은 OCR 줄 안만 봄
    OcrLines,
}

/// 글자마다 구간 번호와 구간별 [시작, 끝) (경계 문자 탭·줄바꿈은 어느 구간에도 문맥으로 들어가지 않게 따로 구간)
fn segments(chars: &[char], kind: TextKind) -> (Vec<usize>, Vec<(usize, usize)>) {
    let mut id = vec![0; chars.len()];
    let mut bounds = Vec::new();
    let mut start = 0;
    let next_non_ws = |i: usize| chars[i..].iter().find(|c| !c.is_whitespace());
    for i in 0..chars.len() {
        let c = chars[i];
        let hard = c == '\t' || c == '\n';
        let sentence_end = kind == TextKind::Prose
            && matches!(c, '.' | '!' | '?' | '。')
            && chars.get(i + 1).is_none_or(|n| n.is_whitespace())
            && !(i > 0
                && chars[i - 1].is_ascii_digit()
                && next_non_ws(i + 1).is_some_and(char::is_ascii_digit));
        id[i] = bounds.len();
        if hard || sentence_end {
            let end = if hard { i } else { i + 1 };
            bounds.push((start, end));
            start = i + 1;
        }
    }
    bounds.push((start, chars.len()));
    (id, bounds)
}

/// 정규화 텍스트에서 바이트 → 글자 위치
fn byte_to_char_table(s: &str) -> Vec<usize> {
    let mut t = vec![0; s.len() + 1];
    let mut ci = 0;
    for (bi, ch) in s.char_indices() {
        for k in 0..ch.len_utf8() {
            t[bi + k] = ci;
        }
        ci += 1;
    }
    t[s.len()] = ci;
    t
}

/// 탐지 한 번에 쓰는 공통 입력
struct Doc<'a> {
    norm: &'a Normalized,
    chars: &'a [char],
    b2c: &'a [usize],
    seg_id: &'a [usize],
    seg: &'a [(usize, usize)],
    today: Ymd,
}

/// 값의 문맥: `before`(값 앞쪽 — need·deny 모두 봄), `after`(값 뒤쪽 — need만 봄).
/// 대소문자 무시 팩이면 소문자로 바꿔 둔다
struct Ctx {
    before: String,
    after: String,
}

impl Ctx {
    fn new(key_line: Option<String>, before: String, after: String, ignore_case: bool) -> Self {
        // 키 줄은 줄바꿈으로 이어 붙여 앞 줄 끝과 이어진 단어가 생기지 않게
        let before = match key_line {
            Some(k) => format!("{k}\n{before}"),
            None => before,
        };
        if ignore_case {
            Ctx {
                before: before.to_lowercase(),
                after: after.to_lowercase(),
            }
        } else {
            Ctx { before, after }
        }
    }

    /// need 중 하나가 앞뒤 어디든 있고(need가 없으면 통과), deny는 앞쪽에 없음
    fn allows(&self, need: &[String], deny: &[String], ignore_case: bool) -> bool {
        let has = |hay: &str, k: &String| {
            if ignore_case {
                hay.contains(k.to_lowercase().as_str())
            } else {
                hay.contains(k.as_str())
            }
        };
        let need_ok = need.is_empty()
            || need
                .iter()
                .any(|k| has(&self.before, k) || has(&self.after, k));
        need_ok && !deny.iter().any(|k| has(&self.before, k))
    }
}

/// `pos`가 든 줄의 바로 윗줄이 "키 줄"(앞뒤 공백 뺀 1~`max`글자, 숫자 없음)이면 그 글자들. `max` 0 = 끔.
/// OCR 쪽 텍스트는 행 사이가 줄바꿈이라 위 행 전체(칸은 탭으로 이어짐)가 윗줄이다
fn key_line_above(chars: &[char], pos: usize, max: usize) -> Option<String> {
    if max == 0 {
        return None;
    }
    let nl = chars[..pos.min(chars.len())]
        .iter()
        .rposition(|c| *c == '\n')?;
    let start = chars[..nl]
        .iter()
        .rposition(|c| *c == '\n')
        .map_or(0, |i| i + 1);
    let line: String = chars[start..nl].iter().collect();
    let core = line.trim();
    let n = core.chars().count();
    (n > 0 && n <= max && !core.chars().any(|c| c.is_ascii_digit())).then(|| core.to_string())
}

impl Doc<'_> {
    /// 매치 [ws, we)의 문맥 (chars: 앞쪽 window 글자 / sentence: 같은 구간의 앞·뒤 + 키 줄)
    fn context(&self, pack: &RulePack, window: usize, ws: usize, we: usize) -> Ctx {
        let s = |a: usize, b: usize| self.chars[a..b.max(a)].iter().collect::<String>();
        let ic = pack.context_ignore_case;
        match pack.context_scope {
            ContextScope::Chars => {
                Ctx::new(None, s(ws.saturating_sub(window), ws), String::new(), ic)
            }
            ContextScope::Sentence => {
                let first = self.seg[self.seg_id.get(ws).copied().unwrap_or(0)].0;
                let last = self.seg[self.seg_id.get(we.saturating_sub(1)).copied().unwrap_or(0)].1;
                let key = key_line_above(self.chars, ws, pack.context_key_line_max_chars);
                Ctx::new(key, s(first.min(ws), ws), s(we, last), ic)
            }
        }
    }
}

fn run_pattern(pack: &RulePack, p: &Pattern, doc: &Doc, out: &mut Vec<Detection>) {
    let Doc {
        norm,
        chars,
        b2c,
        today,
        ..
    } = *doc;
    let text = &norm.text;
    for caps in p.regex.captures_iter(text) {
        let Some(whole) = caps.get(0) else { continue };
        let m = match &p.def.group {
            Some(g) => match caps.name(g) {
                Some(m) => m,
                None => continue,
            },
            None => whole,
        };
        let (ws, we) = (b2c[whole.start()], b2c[whole.end()]);
        let (mut s, mut e) = (b2c[m.start()], b2c[m.end()]);
        while s < e && chars[s].is_whitespace() {
            s += 1;
        }
        while e > s && (chars[e - 1].is_whitespace() || chars[e - 1] == ',') {
            e -= 1;
        }
        if s >= e {
            continue;
        }
        if p.def.digit_boundary {
            let digit = |i: Option<usize>| {
                i.and_then(|i| chars.get(i))
                    .is_some_and(char::is_ascii_digit)
            };
            let before = digit(ws.checked_sub(1))
                || (ws >= 2 && chars[ws - 1] == '-' && digit(Some(ws - 2)));
            let after = digit(Some(we)) || (chars.get(we) == Some(&'-') && digit(Some(we + 1)));
            if before || after {
                continue;
            }
        }
        let ctx = doc.context(pack, p.def.window, ws, we);
        if !ctx.allows(
            &p.def.need_context,
            &p.def.deny_context,
            pack.context_ignore_case,
        ) {
            continue;
        }
        let value: String = chars[s..e].iter().collect();
        let label = match p.def.validator {
            Some(v) => match validate(v, &value, p.def.label, today) {
                Some(l) => l,
                None => continue,
            },
            None => p.def.label,
        };
        if label == Label::Name {
            // 바로 뒤에 붙은 글자 (잡은 글이 긴 낱말의 앞부분인지 볼 때 쓴다)
            let next = chars.get(e).copied().filter(|c| !c.is_whitespace());
            if pack.is_not_a_key_name(&value, next) {
                continue;
            }
            // 잡은 글 뒤로 같은 칸에 문장이 이어지면 안내문이다
            let from = e.min(chars.len());
            let cell_end = chars[from..]
                .iter()
                .position(|c| *c == '\t' || *c == '\n')
                .map_or(chars.len(), |k| from + k);
            if pack.key_name_in_sentence(&value, &chars[from..cell_end]) {
                continue;
            }
        }
        let (os, oe) = norm.to_original(CharOffset(s), CharOffset(e));
        out.push(Detection {
            label,
            start: os,
            end: oe,
            detector: Detector::Rule,
        });
    }
}

/// 규칙 팩으로 탐지 (텍스트 문서, 원문 글자 위치)
pub fn detect(pack: &RulePack, text: &str) -> Vec<Detection> {
    detect_in(pack, text, TextKind::Prose)
}

/// 규칙 팩으로 탐지 — 텍스트 종류([`TextKind`])에 따라 `sentence` 문맥 구간을 나눈다 (원문 글자 위치)
pub fn detect_in(pack: &RulePack, text: &str, kind: TextKind) -> Vec<Detection> {
    let norm = Normalized::new(text);
    let chars: Vec<char> = norm.text.chars().collect();
    let b2c = byte_to_char_table(&norm.text);
    let (seg_id, seg) = segments(&chars, kind);
    let doc = Doc {
        norm: &norm,
        chars: &chars,
        b2c: &b2c,
        seg_id: &seg_id,
        seg: &seg,
        today: today_kst(),
    };
    let mut out = Vec::new();
    // 문서 전체 문맥 (규칙 doc_context): 빈칸을 뺀 글에서 찾는다 ("임 금 대 장"으로 읽혀도 맞게)
    let flat: Option<String> = pack
        .patterns
        .iter()
        .any(|p| !p.def.doc_context.is_empty())
        .then(|| chars.iter().filter(|c| !c.is_whitespace()).collect());
    for p in &pack.patterns {
        let in_doc = p.def.doc_context.is_empty()
            || flat
                .as_ref()
                .is_some_and(|t| p.def.doc_context.iter().any(|w| t.contains(w.as_str())));
        // 정책으로 끈 규칙 ([policy] off_patterns)
        let off = pack.policy.off_patterns.iter().any(|id| *id == p.def.id);
        if in_doc && !off {
            run_pattern(pack, p, &doc, &mut out);
        }
    }
    out
}

/// [s, e)가 든 줄(줄바꿈 사이 + 키 줄)에 그 라벨 패턴 중 하나의 문맥이 있는가 (need는 줄 전체, deny는 값 앞쪽)
fn line_context_ok(pack: &RulePack, chars: &[char], s: usize, e: usize, label: Label) -> bool {
    let ls = chars[..s]
        .iter()
        .rposition(|c| *c == '\n')
        .map_or(0, |i| i + 1);
    let le = chars[e..]
        .iter()
        .position(|c| *c == '\n')
        .map_or(chars.len(), |i| e + i);
    let key = key_line_above(chars, s, pack.context_key_line_max_chars);
    let ic = pack.context_ignore_case;
    let ctx = Ctx::new(
        key,
        chars[ls..s].iter().collect(),
        chars[e..le].iter().collect(),
        ic,
    );
    pack.patterns.iter().any(|p| {
        p.def.label == label
            && !p.def.need_context.is_empty()
            && ctx.allows(&p.def.need_context, &p.def.deny_context, ic)
    })
}

/// 찾은 값과 같은 문자열(팩 `propagate_min_chars` 글자 이상, `no_propagate` 라벨 제외)을
/// 문서 안 다른 위치에서도 찾아 더한다. `propagate_need_context` 라벨은 그 라벨 문맥이 있는 줄에만
pub fn propagate(pack: &RulePack, text: &str, found: &[Detection]) -> Vec<Detection> {
    let chars: Vec<char> = text.chars().collect();
    let mut values: Vec<(Vec<char>, Label)> = Vec::new();
    let digit = |i: Option<usize>| i.and_then(|i| chars.get(i)).is_some_and(char::is_ascii_digit);
    let sep = |i: Option<usize>| {
        i.and_then(|i| chars.get(i))
            .is_some_and(|c| matches!(c, ',' | '.' | '-'))
    };
    // 숫자 값이 더 긴 숫자의 일부인가 (팩 `propagate_digit_boundary`): 바깥이 숫자거나 구분자 건너 숫자
    let inside_number = |s: usize, e: usize| {
        let head = chars[s].is_ascii_digit()
            && (digit(s.checked_sub(1)) || (sep(s.checked_sub(1)) && digit(s.checked_sub(2))));
        let tail =
            chars[e - 1].is_ascii_digit() && (digit(Some(e)) || (sep(Some(e)) && digit(Some(e + 1))));
        head || tail
    };
    for d in found.iter().filter(|d| {
        pack.propagates(d.label)
            && !(pack.policy.no_propagate_ner && d.detector == Detector::Ner)
    }) {
        let v: Vec<char> = chars[d.start.0.min(chars.len())..d.end.0.min(chars.len())].to_vec();
        let core = v.iter().filter(|c| !c.is_whitespace()).count();
        if core >= pack.policy.propagate_min_chars && !values.iter().any(|(x, _)| *x == v) {
            values.push((v, d.label));
        }
    }
    let mut out = Vec::new();
    for (v, label) in values {
        let n = v.len();
        let mut i = 0;
        while i + n <= chars.len() {
            if chars[i..i + n] == v[..] {
                if !found.iter().any(|d| d.overlaps(i, i + n))
                    && !(pack.policy.propagate_digit_boundary && inside_number(i, i + n))
                    && (!pack.propagates_only_with_context(label)
                        || line_context_ok(pack, &chars, i, i + n, label))
                {
                    out.push(Detection {
                        label,
                        start: CharOffset(i),
                        end: CharOffset(i + n),
                        detector: Detector::Propagated,
                    });
                }
                i += n;
            } else {
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack() -> RulePack {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(rulepack::DEFAULT_PACK);
        RulePack::load(&p).unwrap_or_else(|e| panic!("{e}"))
    }

    /// 시험 설정 (2026-11-14, 되돌림 — ISSUE-009): 기본 팩 + sentence·대소문자 무시·키 줄 40글자·
    /// SALARY 문맥 줄 전파·need "태어"/"Bonus". 기능 자체는 팩 설정으로 남아 있어 여기서 검증한다
    fn pack_trial() -> RulePack {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(rulepack::DEFAULT_PACK);
        let mut src = std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{e}"));
        for (a, b) in [
            ("context_scope = \"chars\"", "context_scope = \"sentence\""),
            ("context_ignore_case = false", "context_ignore_case = true"),
            (
                "context_key_line_max_chars = 0",
                "context_key_line_max_chars = 40",
            ),
            (
                "propagate_need_context = []",
                "propagate_need_context = [\"SALARY\"]",
            ),
            ("\"만 나이\"]", "\"만 나이\", \"태어\"]"),
            (
                "\"bonus\", \"overtime\"",
                "\"bonus\", \"Bonus\", \"overtime\"",
            ),
        ] {
            assert_eq!(src.matches(a).count(), 1, "{a}");
            src = src.replace(a, b);
        }
        RulePack::parse(&src).unwrap_or_else(|e| panic!("{e}"))
    }

    fn found(text: &str) -> Vec<(Label, String)> {
        let chars: Vec<char> = text.chars().collect();
        detect(&pack(), text)
            .into_iter()
            .map(|d| (d.label, chars[d.start.0..d.end.0].iter().collect()))
            .collect()
    }

    #[test]
    fn structured_ids_and_hard_negatives() {
        // 합성 규칙으로 만든 가짜 번호 (실제 사람과 무관)
        let f = found("주민등록번호: 900101-1234568, 외국인등록번호 ８９０２１５－５１２３４５６");
        assert!(f.contains(&(Label::Rrn, "900101-1234568".into())), "{f:?}");
        assert!(
            f.iter()
                .any(|(l, v)| *l == Label::Frn && v == "８９０２１５－５１２３４５６"),
            "{f:?}"
        );
        // 무효 날짜·법인등록번호 문맥은 버림
        assert!(found("자산번호: 901341-1234567").is_empty());
        assert!(found("법인등록번호 110111-1234567").is_empty());
        // 더 긴 번호의 일부는 잡지 않음
        assert!(
            found("번호 9001011234567890")
                .iter()
                .all(|(l, _)| *l != Label::Rrn)
        );
    }

    #[test]
    fn partially_masked_id13_uses_date_check() {
        let today = date::Ymd {
            year: 2026,
            month: 11,
            day: 14,
        };
        let v = |s: &str| validate_id13_at(s, today);
        // 합성 규칙으로 만든 가짜 번호 (실제 사람과 무관)
        assert_eq!(v("900101-1******"), Some(Label::Rrn));
        assert_eq!(v("900101-*******"), Some(Label::Rrn));
        assert_eq!(v("9001XX-2XXXXXX"), Some(Label::Rrn));
        assert_eq!(v("90●●●●-6●●●●●●"), Some(Label::Frn));
        assert_eq!(v("85○○○○ ○○○○○○○"), Some(Label::Rrn));
        assert_eq!(v("881###-5######"), Some(Label::Frn));
        assert_eq!(v("0501xx-4xxxxxx"), Some(Label::Rrn));
        // 연도가 가려짐 · 7번째가 9 · 없는 날짜(2월 30일) · 13년이 안 됨 · 자릿수 틀림
        assert_eq!(v("******-1******"), None);
        assert_eq!(v("900101-9******"), None);
        assert_eq!(v("900230-1******"), None);
        assert_eq!(v("200101-3******"), None);
        assert_eq!(v("900101-1*****"), None);
        // 가림 없는 13자리는 기존 규칙 그대로
        assert_eq!(v("900101-1234568"), Some(Label::Rrn));
    }

    #[test]
    fn pack_020_masked_ids_birth_dates_and_salary() {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/rulepacks/kr-contract-0.2.0.toml");
        let pack = RulePack::load(&p).unwrap_or_else(|e| panic!("{e}"));
        let found = |text: &str| -> Vec<(Label, String)> {
            let chars: Vec<char> = text.chars().collect();
            detect(&pack, text)
                .into_iter()
                .map(|d| (d.label, chars[d.start.0..d.end.0].iter().collect()))
                .collect()
        };
        let has = |text: &str, l: Label, v: &str| {
            let f = found(text);
            assert!(f.contains(&(l, v.into())), "{text} → {f:?}");
        };
        let none = |text: &str, l: Label| {
            let f = found(text);
            assert!(f.iter().all(|(x, _)| *x != l), "{text} → {f:?}");
        };
        // 부분 가림 번호 (합성 규칙으로 만든 가짜 값) — 13자리 전체를 가림
        has("주민등록번호\t9001●●-1●●●●●●", Label::Rrn, "9001●●-1●●●●●●");
        has(
            "외국인등록번호 88XXXX-XXXXXXX",
            Label::Rrn,
            "88XXXX-XXXXXXX",
        );
        has(
            "외국인등록번호 880101-6######",
            Label::Frn,
            "880101-6######",
        );
        none("관리코드 ******-*******", Label::Rrn);
        // 생년월일 키 변형·형식
        has("출생일\t90.03.07", Label::BirthDate, "90.03.07");
        has("생일 : 1990년 3월 7일", Label::BirthDate, "1990년 3월 7일");
        has("생년\t900307", Label::BirthDate, "900307");
        none("생년월일 : 2025.06.05", Label::BirthDate);
        // 키 없는 날짜: 앞 문맥이 있어야 하고, 계약·기간 문맥이면 버림
        has(
            "근로자의 출생 연월일은 1990-3-7이며",
            Label::BirthDate,
            "1990-3-7",
        );
        none("회사는 1990.03.07 설립되었다", Label::BirthDate);
        none(
            "근로자의 만 나이와 관계없이 근속 기간은 최초 입사일 2005.03.02부터",
            Label::BirthDate,
        );
        // 급여: 문맥이 있을 때만, 최저임금·벌금 문맥 제외
        has("- 월(일, 시간)급 : 2,500,000원", Label::Salary, "2,500,000");
        has(
            "근로자의 월 급여는 2,800,000원으로",
            Label::Salary,
            "2,800,000",
        );
        none("근로자의 시급은 최저임금 10,320원 이상", Label::Salary);
        none("회사는 근로자의 급여에서 벌금 300,000원을", Label::Salary);
        none("회사는 교육비 300,000원을 지원", Label::Salary);
        // OCR이 쉼표를 마침표로 읽은 금액 (구분자 [,.])
        has("- 월급 : 1.800,000원", Label::Salary, "1.800,000");
        has("Monthly wage: (2.500.000)won", Label::Salary, "2.500.000");
        // 날짜·버전·소수는 금액이 아님 (원이 없거나 세 자리 묶음이 아님)
        none("임금 지급일 2025.06.05 기준", Label::Salary);
        none("임금 계산 프로그램 2.100.300 버전", Label::Salary);
        none("시급 인상률 1.5%, 임금 2025.6.5원", Label::Salary);
    }

    fn pack_010() -> RulePack {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/rulepacks/kr-contract-0.1.0.toml");
        RulePack::load(&p).unwrap_or_else(|e| panic!("{e}"))
    }

    fn found_with(pack: &RulePack, text: &str, kind: TextKind) -> Vec<(Label, String)> {
        let chars: Vec<char> = text.chars().collect();
        detect_in(pack, text, kind)
            .into_iter()
            .map(|d| (d.label, chars[d.start.0..d.end.0].iter().collect()))
            .collect()
    }

    #[test]
    fn phones_and_negatives() {
        let line = "연 락 처 : 010-1234-5678, 대표번호 1588-1234, 팩스 031-123-4567";
        // chars(0.1.0·0.2.0): 앞쪽 12글자만 봄
        for p in [pack_010(), pack()] {
            let f = found_with(&p, line, TextKind::Prose);
            assert_eq!(f, vec![(Label::Phone, "010-1234-5678".into())]);
        }
        // sentence(시험 설정): 칸이 나뉘면 같은 결과
        let cells = "연 락 처 : 010-1234-5678\t대표번호 1588-1234\t팩스 031-123-4567";
        for kind in [TextKind::Prose, TextKind::OcrLines] {
            let f = found_with(&pack_trial(), cells, kind);
            assert_eq!(f, vec![(Label::Phone, "010-1234-5678".into())], "{kind:?}");
        }
        // 한 문장 안이어도 deny는 값 앞쪽만 봐서 뒤쪽 "대표번호"에 걸리지 않음
        let f = found_with(&pack_trial(), line, TextKind::Prose);
        assert_eq!(f, vec![(Label::Phone, "010-1234-5678".into())]);
        // 앞쪽에 deny가 있으면 그대로 버림
        assert!(found_with(&pack_trial(), "대표번호 010-1234-5678", TextKind::Prose).is_empty());
    }

    #[test]
    fn deny_before_only_need_ignores_case_and_new_keywords() {
        let p = pack_trial();
        let has = |text: &str, l: Label, v: &str| {
            let f = found_with(&p, text, TextKind::Prose);
            assert!(f.contains(&(l, v.into())), "{text} → {f:?}");
        };
        // v01 꼴: 날짜 뒤 "계약"은 deny로 보지 않음
        has(
            "1. 근로자의 출생 연월일은 1990-3-7이며, 계약일 현재 만 36세이다.",
            Label::BirthDate,
            "1990-3-7",
        );
        // v03 꼴: "태어"
        has(
            "2. 1990.03.07에 태어난 근로자는 청소년 보호 규정의 적용 대상이 아니다.",
            Label::BirthDate,
            "1990.03.07",
        );
        // 대소문자 무시: Bonus·BONUS
        has("- Bonus: (300,000)won", Label::Salary, "300,000");
        has("- BONUS: (300,000)won", Label::Salary, "300,000");
        // 앞쪽 deny는 여전히 버림
        let f = found_with(&p, "계약기간 중 출생 1990.03.07", TextKind::Prose);
        assert!(f.iter().all(|(l, _)| *l != Label::BirthDate), "{f:?}");
        // 기본 팩(0.2.0)은 대소문자 구분 그대로
        let f = found_with(&pack(), "- BONUS: (300,000)won", TextKind::Prose);
        assert!(f.is_empty(), "{f:?}");
    }

    #[test]
    fn key_line_above_joins_context_only_when_short_and_digit_free() {
        let p = pack_trial();
        let text = "- 기타급여(제수당 등) : 있음 (V), 없음 ( )\n· 교통비 150,000원, 식대 200,000원";
        for kind in [TextKind::Prose, TextKind::OcrLines] {
            let f = found_with(&p, text, kind);
            assert!(f.contains(&(Label::Salary, "150,000".into())), "{f:?}");
            assert!(f.contains(&(Label::Salary, "200,000".into())), "{f:?}");
        }
        // 윗줄에 숫자가 있으면 키 줄이 아님
        let f = found_with(
            &p,
            "- 기타급여 1건 : 있음\n· 교통비 150,000원",
            TextKind::Prose,
        );
        assert!(f.is_empty(), "{f:?}");
        // 윗줄이 길면 키 줄이 아님
        let long = format!("{} 급여\n· 교통비 150,000원", "가".repeat(45));
        assert!(found_with(&p, &long, TextKind::Prose).is_empty());
        // 키 줄의 deny도 앞쪽 문맥으로 봄
        let f = found_with(&p, "최저임금 안내\n시급 10,320원", TextKind::Prose);
        assert!(f.is_empty(), "{f:?}");
        // chars 팩은 키 줄을 쓰지 않음 — 기본 팩은 앞 40글자 안 "기타급여"로 첫 금액만 잡음
        let f = found_with(&pack(), text, TextKind::Prose);
        assert_eq!(f, vec![(Label::Salary, "150,000".into())], "{f:?}");
    }

    #[test]
    fn sentence_segments_split_on_cells_lines_and_sentence_ends() {
        let text = "가. 1990. 3. 7. 생\t칸\n다음 문장! 끝";
        let chars: Vec<char> = text.chars().collect();
        let seg = |kind| {
            let (_, b) = segments(&chars, kind);
            b.iter()
                .map(|(s, e)| chars[*s..*e].iter().collect::<String>())
                .collect::<Vec<_>>()
        };
        // 숫자 사이 "1990. 3."은 끊지 않고, "7. 생"은 끊음
        assert_eq!(
            seg(TextKind::Prose),
            vec!["가.", " 1990. 3. 7.", " 생", "칸", "다음 문장!", " 끝"]
        );
        assert_eq!(
            seg(TextKind::OcrLines),
            vec!["가. 1990. 3. 7. 생", "칸", "다음 문장! 끝"]
        );
    }

    #[test]
    fn sentence_scope_reads_context_after_the_value_and_stops_at_sentence_end() {
        let p = pack_trial();
        // 문맥이 날짜 뒤에만 있는 문장 (chars는 앞만 봐서 놓침)
        let text = "근로자는 1990.03.07에 출생하였다.";
        assert!(
            found_with(&p, text, TextKind::Prose)
                .contains(&(Label::BirthDate, "1990.03.07".into()))
        );
        assert!(found_with(&pack(), text, TextKind::Prose).is_empty());
        // 앞 문장의 deny 단어(지급)는 다음 문장에 영향 없음
        let text = "임금은 매월 지급한다. 근로자의 생년월일은 1990.03.07이다.";
        assert!(
            found_with(&p, text, TextKind::Prose)
                .contains(&(Label::BirthDate, "1990.03.07".into()))
        );
        // 한 줄 두 번째 수당: 같은 줄 앞쪽의 "수당"이 문맥
        let text = "- 고정적 수당: (교통비 수당 : 170,000원), (식대 지원: 300,000원)";
        let f = found_with(&p, text, TextKind::Prose);
        assert!(f.contains(&(Label::Salary, "300,000".into())), "{f:?}");
    }

    #[test]
    fn salary_propagates_only_to_lines_with_salary_context() {
        let p = pack_trial();
        let salary = |text: &str| -> Vec<Detection> {
            detect(&p, text)
                .into_iter()
                .filter(|d| d.label == Label::Salary)
                .collect()
        };
        // 벌금 줄(급여 문맥 없음)로는 퍼지지 않음
        let text = "월 급여 200,000원\n벌금 200,000원";
        let d = salary(text);
        assert_eq!(d.len(), 1);
        assert!(propagate(&p, text, &d).is_empty());
        // 기본 팩(제한 없음)이면 같은 금액이 퍼짐
        assert_eq!(propagate(&pack(), text, &d).len(), 1);
        // 급여 문맥 줄에는 "원"이 없어도 퍼짐 / 같은 줄이어도 값 앞에 deny가 있으면 안 퍼짐
        let text = "월 급여 2,000,000원\n수습기간 급여 2,000,000 (90%)\n급여 공제: 벌금 2,000,000";
        let d = salary(text);
        assert_eq!(d.len(), 1);
        let chars: Vec<char> = text.chars().collect();
        let got: Vec<usize> = propagate(&p, text, &d)
            .iter()
            .map(|x| chars[..x.start.0].iter().filter(|c| **c == '\n').count())
            .collect();
        assert_eq!(got, vec![1]);
    }

    #[test]
    fn trial_settings_lose_wrapped_repeated_amounts_that_default_pack_covers() {
        // 시험 설정을 되돌린 이유 (dev2_s45 이미지에서 확인한 꼴, 숫자는 가짜):
        // 수습 두 번째 금액이 줄바꿈으로 갈려 "(…) won"만 남으면, 윗줄에 숫자가 있어 키 줄이 아니고
        // 급여 단어도 없어 문맥 줄 전파도 안 됨. 기본 팩은 앞 40글자 문맥 또는 제한 없는 전파로 가림
        let text = "* Wage during probation period: (2,000,000)won, but for up to the first 3 months of probation period:\n(1,800,000) won\n- Monthly wage: (1,800,000)won";
        let covered = |p: &RulePack| {
            let mut d = detect_in(p, text, TextKind::OcrLines);
            d.extend(propagate(p, text, &d));
            let chars: Vec<char> = text.chars().collect();
            d.iter()
                .filter(|x| x.label == Label::Salary)
                .map(|x| chars[..x.start.0].iter().filter(|c| **c == '\n').count())
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert!(covered(&pack()).contains(&1));
        assert!(!covered(&pack_trial()).contains(&1));
    }

    #[test]
    fn names_addresses_by_form_keys() {
        let f = found(
            "성 명 : 홍길동 (서명)\n주 소 : 서울특별시 강남구 테헤란로 123, 101동 1203호 (역삼동)\n",
        );
        assert!(f.contains(&(Label::Name, "홍길동".into())), "{f:?}");
        assert!(
            f.contains(&(
                Label::Address,
                "서울특별시 강남구 테헤란로 123, 101동 1203호 (역삼동)".into()
            )),
            "{f:?}"
        );
    }

    /// 값이 빈 이름 키 뒤에서 줄을 넘어 다음 줄의 낱말을 이름으로 잡지 않는다 (2026-11-20, ISSUE-007 —
    /// AI Hub 서식에서 "성명:" 다음 줄의 "주민등록"을 잡던 오탐). 같은 줄·표 칸(탭)의 값은 그대로 잡는다
    #[test]
    fn name_key_does_not_cross_lines_or_take_key_words() {
        let names = |text: &str| -> Vec<String> {
            found(text)
                .into_iter()
                .filter(|(l, _)| *l == Label::Name)
                .map(|(_, v)| v)
                .collect()
        };
        // 줄을 넘지 않음
        assert!(names("성명:\n주민등록번호:\n주소:\n").is_empty());
        assert!(names("대표자 :\n사내이사 선임의 건\n").is_empty());
        assert!(names("성 명 :\n홍길동\n").is_empty());
        // 같은 줄의 다른 키·문장 속 낱말은 이름이 아님
        assert!(names("성명:    주민번호:    전화번호:").is_empty());
        assert!(names("성명\t\t주민등록번호\t").is_empty());
        assert!(names("회사의 대내외적 법률적 대표자로서의 권한").is_empty());
        // 같은 줄·표 칸의 값은 그대로
        assert_eq!(names("성명: 홍길동\n주민등록번호:"), ["홍길동"]);
        assert_eq!(names("성 명\t홍길동\t(서명)"), ["홍길동"]);
        assert_eq!(names("대표자 : 김철수 (인)"), ["김철수"]);
        // 3차: 표준 양식 밖 서식의 이름 키 `대표이사`·`성함` — 키와 값 사이가 떨어져 있을 때만
        assert_eq!(names("대표이사 : 김철수 (인)"), ["김철수"]);
        assert_eq!(names("대표이사\t김철수"), ["김철수"]);
        assert_eq!(names("성 함 : 홍길동"), ["홍길동"]);
        assert!(names("회사의 대표이사로서 직무를 수행한다").is_empty());
        assert!(names("임기 만료 전 대표이사직을 사임하는 경우").is_empty());
        assert!(names("대표이사 명의에 의한 서면 통지").is_empty());
        assert!(names("대표이사 근로계약서").is_empty());
    }

    /// 생년월일·본국주소 키도 값이 빈 칸 뒤에서 줄을 넘지 않는다 (2026-11-20, ISSUE-007 — 이름 키와 같은 원인)
    #[test]
    fn birth_and_home_address_keys_do_not_cross_lines() {
        // 같은 값을 키 패턴과 문맥 패턴(birth_free)이 함께 잡으므로 겹친 값은 하나로 본다
        let of = |text: &str, label: Label| -> Vec<String> {
            let mut v: Vec<String> = found(text)
                .into_iter()
                .filter(|(l, _)| *l == label)
                .map(|(_, v)| v)
                .collect();
            v.dedup();
            v
        };
        // 줄을 넘지 않음: 다음 줄의 계약일·다른 칸을 잡지 않는다
        assert!(of("생년월일 :\n2025. 3. 2.\n", Label::BirthDate).is_empty());
        assert!(of("본국주소 :\n국내 연락처 Phone in Korea\n", Label::Address).is_empty());
        // 같은 줄·표 칸의 값은 그대로
        assert_eq!(
            of("생년월일 : 1990. 3. 2.\n", Label::BirthDate),
            ["1990. 3. 2"]
        );
        assert_eq!(
            of("생년월일\t1990년 3월 2일", Label::BirthDate),
            ["1990년 3월 2일"]
        );
        assert_eq!(
            of("본국주소\t12 Le Loi, Hanoi\n", Label::Address),
            ["12 Le Loi, Hanoi"]
        );
    }

    /// 0.3.0: 유선전화·팩스 규칙은 정책으로 꺼 두고, 목록에서 빼면 켜진다
    #[test]
    fn pack_030_landline_follows_off_patterns() {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/rulepacks/kr-contract-0.3.0.toml");
        let mut p3 = RulePack::load(&p).unwrap_or_else(|e| panic!("{e}"));
        let text = "(팩스 번호) 02-569-7589\n사업장 전화번호 031-803-3747\n대표번호 1800-6183\n휴대전화 010-2534-8251";
        let phones = |pack: &RulePack| -> Vec<String> {
            let cs: Vec<char> = text.chars().collect();
            detect(pack, text)
                .into_iter()
                .filter(|d| d.label == Label::Phone)
                .map(|d| cs[d.start.0..d.end.0].iter().collect())
                .collect()
        };
        // 꺼져 있으면 휴대전화만
        assert_eq!(phones(&p3), ["010-2534-8251"]);
        // 켜면 유선전화·팩스·대표번호도
        p3.policy.off_patterns.clear();
        let mut on = phones(&p3);
        on.sort();
        assert_eq!(on, ["010-2534-8251", "02-569-7589", "031-803-3747", "1800-6183"]);
    }

    #[test]
    fn pack_030_propagation_keeps_out_of_longer_numbers_and_skips_ner() {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/rulepacks/kr-contract-0.3.0.toml");
        let p3 = RulePack::load(&p).unwrap_or_else(|e| panic!("{e}"));
        // 같은 금액은 퍼지지만 더 긴 숫자 안으로는 퍼지지 않음
        let text = "월 급여 200,000원\n식대 200,000\n합계 1,200,000 / 200,000,000";
        let d: Vec<Detection> = detect(&p3, text)
            .into_iter()
            .filter(|d| d.label == Label::Salary)
            .collect();
        assert_eq!(d.len(), 1, "{d:?}");
        let chars: Vec<char> = text.chars().collect();
        let lines = |p: &RulePack| -> Vec<usize> {
            propagate(p, text, &d)
                .iter()
                .map(|x| chars[..x.start.0].iter().filter(|c| **c == '\n').count())
                .collect()
        };
        assert_eq!(lines(&p3), vec![1]);
        // 0.2.0은 경계를 보지 않아 긴 숫자 안까지 퍼짐
        assert_eq!(lines(&pack()), vec![1, 2, 2]);
        // NER이 찾은 값은 퍼뜨리지 않음 (규칙이 찾은 같은 값은 퍼짐)
        let text = "담당 김영숙\n확인 김영숙";
        let found = |detector| {
            vec![Detection {
                label: Label::Name,
                start: CharOffset(3),
                end: CharOffset(6),
                detector,
            }]
        };
        assert!(propagate(&p3, text, &found(Detector::Ner)).is_empty());
        assert_eq!(propagate(&p3, text, &found(Detector::Rule)).len(), 1);
        assert_eq!(propagate(&pack(), text, &found(Detector::Ner)).len(), 1);
        // 이름 키 뒤의 긴 낱말·회사 이름은 이름이 아님, 이름은 그대로
        let names = |text: &str| -> Vec<String> {
            let c: Vec<char> = text.chars().collect();
            detect(&p3, text)
                .into_iter()
                .filter(|d| d.label == Label::Name)
                .map(|d| c[d.start.0..d.end.0].iter().collect())
                .collect()
        };
        // 띄어쓰기 없이 읽힌 주소도 잡음, 시·군·구 없는 글은 주소가 아님
        let addr = |text: &str| detect(&p3, text).iter().any(|d| d.label == Label::Address);
        assert!(addr("서울송파구백제고분로41길44-30, 114동 403"));
        assert!(addr("경기도화성시병점구기산말길96"));
        assert!(!addr("부산물로 3개를 처리한다"));
        assert!(names("성명 주민등록번호 전화번호").is_empty());
        assert!(names("대표자 : 한빛건설").is_empty());
        assert_eq!(names("성명 : 홍길동은 위와 같이"), ["홍길동은"]);
        assert_eq!(names("대표자 : 김철수 (인)"), ["김철수"]);
    }

    #[test]
    fn propagation_finds_other_occurrences() {
        let text = "성 명 : 홍길동\n본인은 위 연소근로자 홍길동가 근로를 하는 것에 동의합니다.";
        let d = detect(&pack(), text);
        let p = propagate(&pack(), text, &d);
        assert!(d.len() + p.len() >= 2);
    }
}
