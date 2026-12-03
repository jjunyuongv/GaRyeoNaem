//! 개발용 변형 (`synth --variants`) — 규칙 팩 0.2.0 확인용 (PLAN.md "판정 뒤 개선", ISSUE-009)
//!
//! - 부분 가림 주민·외국인등록번호: 가림 위치(`variant_rrn_mask`)·가림 문자(`variant_mask_char`)
//! - 회사 추가 항목의 생년월일 키(`variant_birth_key`)와 날짜 형식(`variant_birth_format`)
//! - 특약에 변형 문장(`assets/clauses/dev_variants.jsonl`): 키 없는 생년월일·급여 금액과 하드네거티브(오래된 날짜·벌금·최저임금)
//!
//! 비율은 모두 `assets/synth/ratios.toml`. 이 모듈은 `ExtraOptions::variants`가 켜졌을 때만 불린다 (기존 시드 재현성 유지)

use pii_core::Owner;
use rand::RngExt;

use super::values::{Ctx, comma};
use super::{Field, FieldKind, RText, SynthError};
use crate::clauses::{VARIANT_SLOTS, VariantSlot, render_fields};
use crate::fake::date::Ymd;
use crate::fake::{NumberText, pick};

/// 가림 문자 (`variant_mask_char` 키 순서와 같게)
const MASK_CHARS: [char; 6] = ['*', 'X', 'x', '●', '○', '#'];

/// 생년월일 형식 (`variant_birth_format`): YYYY.MM.DD / YYYY-M-D / YYYY년 M월 D일 / YY.MM.DD / YYMMDD
pub fn date_text(ctx: &mut Ctx, d: Ymd) -> Result<String, SynthError> {
    let cfg = ctx.cfg;
    let i = cfg.choose(
        ctx.rng(),
        "variant_birth_format",
        ["dot", "dash_short", "korean", "yy_dot", "yymmdd"],
    )?;
    let Ymd { year, month, day } = d;
    Ok(match i {
        0 => format!("{year}.{month:02}.{day:02}"),
        1 => format!("{year}-{month}-{day}"),
        2 => format!("{year}년 {month}월 {day}일"),
        3 => format!("{:02}.{month:02}.{day:02}", year % 100),
        _ => d.yymmdd(),
    })
}

/// 생년월일 키 (`variant_birth_key`)
pub fn birth_key(ctx: &mut Ctx) -> Result<&'static str, SynthError> {
    const KEYS: [&str; 4] = ["생년월일", "출생일", "생일", "생년"];
    let cfg = ctx.cfg;
    Ok(KEYS[cfg.choose(ctx.rng(), "variant_birth_key", KEYS)?])
}

/// 주민·외국인등록번호 13자리를 비율대로 부분 가림 (`full`이면 가리지 않음). 앞 6자리 뒤에 하이픈
pub fn id13_text(ctx: &mut Ctx, n: &NumberText) -> Result<String, SynthError> {
    let cfg = ctx.cfg;
    let kind = cfg.choose(
        ctx.rng(),
        "variant_rrn_mask",
        ["full", "tail6", "tail7", "day_tail", "mmdd_tail7"],
    )?;
    let digits: Vec<char> = n.digits().chars().collect();
    if kind == 0 || digits.len() != 13 {
        return Ok(n.canonical());
    }
    let c = MASK_CHARS[cfg.choose(
        ctx.rng(),
        "variant_mask_char",
        [
            "star",
            "upper_x",
            "lower_x",
            "black_circle",
            "white_circle",
            "hash",
        ],
    )?];
    let masked = |i: usize| match kind {
        1 => i >= 7,
        2 => i >= 6,
        3 => (4..6).contains(&i) || i >= 7,
        _ => i >= 2,
    };
    let mut s = String::with_capacity(16);
    for (i, d) in digits.into_iter().enumerate() {
        if i == 6 {
            s.push('-');
        }
        s.push(if masked(i) { c } else { d });
    }
    Ok(s)
}

/// 특약에 넣을 변형 문장 0~2개 (`variant_clause`)
pub fn clauses(ctx: &mut Ctx) -> Result<Vec<RText>, SynthError> {
    let cfg = ctx.cfg;
    if cfg.choose(ctx.rng(), "variant_clause", ["yes", "no"])? != 0 {
        return Ok(Vec::new());
    }
    let worker = ctx.person(Owner::Worker)?;
    let n = ctx.rng().random_range(1..=2usize);
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let Some(c) = pick(ctx.rng(), &cfg.variants).cloned() else {
            break;
        };
        let birth = date_text(ctx, worker.birth)?;
        let age = worker.birth.age_at(ctx.contract).to_string();
        let wage = comma(u64::from(ctx.rng().random_range(200..=350u32)) * 10_000);
        // 생년월일 범위 안의 오래된 날짜 (1995~2012년)
        let old = Ymd {
            year: 1995,
            month: 1,
            day: 1,
        }
        .add_days(ctx.rng().random_range(0..=6574));
        let old = date_text(ctx, old)?;
        let fine = comma(u64::from(ctx.rng().random_range(10..=50u32)) * 10_000);
        let min_wage = comma(*pick(ctx.rng(), &[9_860u64, 10_030, 10_320]).unwrap_or(&10_320));
        let r = render_fields(&c.template, |name| {
            Some(match name {
                "BIRTH" => birth.clone(),
                "AGE" => age.clone(),
                "WAGE" => wage.clone(),
                "OLD_DATE" => old.clone(),
                "FINE" => fine.clone(),
                "MIN_WAGE" => min_wage.clone(),
                _ => return None,
            })
        })?;
        let fields = r
            .fields
            .into_iter()
            .map(|(name, s, e)| {
                let kind = match VARIANT_SLOTS.iter().find(|(n, _)| *n == name) {
                    Some((_, VariantSlot::Label(l))) => FieldKind::Label {
                        label: *l,
                        owner: Some(Owner::Worker),
                    },
                    Some((_, VariantSlot::Negative)) => FieldKind::Negative,
                    _ => FieldKind::Plain,
                };
                Field {
                    start: s.0,
                    end: e.0,
                    kind,
                    source: format!("{}:{name}", c.id),
                    hand: false,
                }
            })
            .collect();
        out.push(RText {
            text: r.text,
            fields,
        });
    }
    Ok(out)
}
