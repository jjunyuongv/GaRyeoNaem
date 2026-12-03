//! 서식의 칸 이름(라벨)과 그 칸에 채울 가짜 값.

use std::path::Path;

use anyhow::{Context, Result};
use rand::RngExt;
use synth::fake::address::{AddressStyle, korean_address};
use synth::fake::data::{FakeData, Gender, Generation};
use synth::fake::date::birth_date_for_age;
use synth::fake::finance::{KoreanPassport, account, driver_license, korean_passport};
use synth::fake::ids::{BizKind, RrnKind, bizno, rrn};
use synth::fake::person::{email, korean_name};
use synth::fake::phone::mobile;
use synth::fake::{SynthRng, Ymd, seeded};

use super::texts::TEXTS;

/// 칸에 들어가는 값의 종류
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Name,
    Rrn,
    Address,
    Phone,
    Email,
    Birth,
    BizNo,
    Account,
    Passport,
    DriverLicense,
    Disease,
    Company,
    /// 시간급·일급·월급 (서로 맞물리는 금액)
    WageHour,
    WageDay,
    WageMonth,
    /// 수당 하나
    Allowance,
    /// 지급 총액
    WageTotal,
    /// 공제액
    Deduction,
    /// 실제 받은 금액
    NetPay,
    /// 사람 수 (부양가족 수)
    Count,
    /// 병원·의원 이름
    Clinic,
    /// 약국 이름
    Pharmacy,
    /// 기관의 팩스 번호
    Fax,
    /// 입사한 날
    HireDate,
    /// 서류를 쓴 무렵의 날짜
    RecentDate,
    /// 로마자 성
    RomanSurname,
    /// "이름" 칸: 같은 쪽에 로마자 성 칸이 있으면 로마자 이름, 아니면 한글 성명
    GivenName,
    /// 개인정보가 아닌 글 — [`TEXTS`]의 번호
    Text(u8),
}

impl Kind {
    /// 정답 기록에 쓰는 라벨 이름 (`pii_core::Label`의 직렬화 이름과 같게). 개인정보가 아니면 `NONE`
    pub fn label(self) -> &'static str {
        match self {
            Kind::Name => "NAME",
            Kind::Rrn => "RRN",
            Kind::Address => "ADDRESS",
            Kind::Phone => "PHONE",
            Kind::Email => "EMAIL",
            Kind::Birth => "BIRTH_DATE",
            Kind::BizNo => "BIZ_NO",
            Kind::Account => "ACCOUNT",
            Kind::Passport => "PASSPORT",
            Kind::DriverLicense => "DRIVER_LICENSE",
            Kind::Disease => "HEALTH",
            Kind::WageHour
            | Kind::WageDay
            | Kind::WageMonth
            | Kind::Allowance
            | Kind::WageTotal
            | Kind::Deduction
            | Kind::NetPay => "SALARY",
            // 기관의 유선 번호는 팩 0.3.0 정책에서 가리지 않는다 (규칙 `landline` 끔)
            Kind::Fax => "NONE",
            Kind::RomanSurname | Kind::GivenName => "NAME",
            Kind::Text(i) => TEXTS[usize::from(i)].label,
            Kind::Company
            | Kind::Count
            | Kind::Clinic
            | Kind::Pharmacy
            | Kind::HireDate
            | Kind::RecentDate => "NONE",
        }
    }

    /// 한 줄짜리 표에서도 머리글로 보는가. 금액은 달마다 한 줄씩 적는 표가 많아서 아래 칸부터 본다
    pub fn rows(self) -> usize {
        match self {
            Kind::Text(i) => TEXTS[usize::from(i)].rows,
            _ if self.label() == "SALARY" => 3,
            _ => 1,
        }
    }
}

/// 칸 이름(공백 없이) → 종류. 긴 이름이 먼저 맞도록 [`keys`]에서 길이순으로 정렬한다
const KEYS: &[(&str, Kind)] = &[
    ("성명", Kind::Name),
    ("이름", Kind::GivenName),
    ("사업장전화번호", Kind::Phone),
    ("주소지전화번호", Kind::Phone),
    ("개업일", Kind::RecentDate),
    ("대표자성명", Kind::Name),
    ("대표자", Kind::Name),
    ("세대주성명", Kind::Name),
    ("세대주", Kind::Name),
    ("환자성명", Kind::Name),
    ("환자의성명", Kind::Name),
    ("신고인성명", Kind::Name),
    ("신청인성명", Kind::Name),
    ("주민등록번호", Kind::Rrn),
    ("주민(외국인)등록번호", Kind::Rrn),
    ("환자의주민등록번호", Kind::Rrn),
    ("주소", Kind::Address),
    ("현주소", Kind::Address),
    ("환자의주소", Kind::Address),
    ("사업장주소", Kind::Address),
    ("사업장소재지", Kind::Address),
    ("소재지", Kind::Address),
    ("전입지", Kind::Address),
    ("전화번호", Kind::Phone),
    ("휴대전화번호", Kind::Phone),
    ("휴대전화", Kind::Phone),
    ("휴대폰", Kind::Phone),
    ("연락처", Kind::Phone),
    ("긴급연락처", Kind::Phone),
    ("전자우편주소", Kind::Email),
    ("전자우편", Kind::Email),
    ("이메일주소", Kind::Email),
    ("이메일", Kind::Email),
    ("생년월일", Kind::Birth),
    ("사업자등록번호", Kind::BizNo),
    ("계좌번호", Kind::Account),
    ("여권번호", Kind::Passport),
    ("운전면허번호", Kind::DriverLicense),
    ("병명", Kind::Disease),
    ("상병명", Kind::Disease),
    ("상호", Kind::Company),
    ("사업장명칭", Kind::Company),
    ("사업장명", Kind::Company),
    ("의료기관명칭", Kind::Clinic),
    ("의료기관명", Kind::Clinic),
    ("의료기관의명칭", Kind::Clinic),
    ("명칭", Kind::Clinic),
    ("조제기관의명칭", Kind::Pharmacy),
    ("약국명칭", Kind::Pharmacy),
    ("팩스번호", Kind::Fax),
    ("고용연월일", Kind::HireDate),
    ("입사일", Kind::HireDate),
    ("입사연월일", Kind::HireDate),
    ("조제연월일", Kind::RecentDate),
    ("작성일", Kind::RecentDate),
    ("한글성명", Kind::Name),
    ("주민번호", Kind::Rrn),
    ("본인연락처", Kind::Phone),
    ("성", Kind::RomanSurname),
    ("기본시간급", Kind::WageHour),
    ("기본일급", Kind::WageDay),
    ("기본월급", Kind::WageMonth),
    ("기본급", Kind::WageMonth),
    ("가족수당", Kind::Allowance),
    ("연장근로수당", Kind::Allowance),
    ("휴일근로수당", Kind::Allowance),
    ("야간근로수당", Kind::Allowance),
    ("1인당지급액", Kind::Allowance),
    ("현금", Kind::WageTotal),
    ("총액", Kind::WageTotal),
    ("공제액", Kind::Deduction),
    ("영수액", Kind::NetPay),
    ("부양가족수", Kind::Count),
];

const DISEASES: [&str; 8] = [
    "요추 염좌",
    "급성 위염",
    "제2형 당뇨병",
    "우측 손목 골절",
    "본태성 고혈압",
    "경추 추간판 탈출증",
    "급성 기관지염",
    "좌측 발목 인대 파열",
];
const COMPANY_HEAD: [&str; 8] = [
    "늘해", "한빛", "새봄", "다온", "미르", "가람", "누리", "솔빛",
];
const COMPANY_TAIL: [&str; 5] = ["상사", "테크", "산업", "물산", "건설"];
const CLINIC_TAIL: [&str; 5] = ["의원", "내과의원", "정형외과의원", "병원", "한의원"];
const ROMAN_SURNAMES: [&str; 8] = ["KIM", "LEE", "PARK", "CHOI", "JUNG", "KANG", "YOON", "HAN"];
const ROMAN_GIVEN: [&str; 8] = [
    "MINJUN", "SEOYEON", "JIHO", "HAEUN", "DOYUN", "SUBIN", "YEJIN", "HYUNWOO",
];

/// 칸 이름 목록 (글자 단위, 긴 것부터)
pub fn keys() -> Vec<(Vec<char>, Kind)> {
    let texts = TEXTS
        .iter()
        .enumerate()
        .map(|(i, t)| (t.key, Kind::Text(i as u8)));
    let mut v: Vec<(Vec<char>, Kind)> = KEYS
        .iter()
        .copied()
        .chain(texts)
        .map(|(k, kind)| (k.chars().collect(), kind))
        .collect();
    v.sort_by_key(|k| std::cmp::Reverse(k.0.len()));
    v
}

/// 가짜 값 생성기 (시드 고정)
pub struct Values {
    rng: SynthRng,
    data: FakeData,
    /// 나이를 세는 기준일
    at: Ymd,
    /// 이 문서의 기본 월급 (원). 시간급·일급·총액이 여기에 맞물린다
    wage: Option<u64>,
    /// 이 문서에 처음 적은 이름. 서명에 같은 이름을 쓴다
    signer: Option<String>,
    /// 이 문서에 마지막으로 적은 날짜. 다음 날짜는 이보다 조금 뒤다
    date: Option<Ymd>,
    /// 지금 쪽에 로마자 성 칸이 있나 ("이름" 칸에 로마자를 적는다)
    pub roman: bool,
}

/// 세 자리마다 쉼표
fn money(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Values {
    pub fn load(root: &Path) -> Result<Self> {
        Ok(Values {
            rng: seeded(0),
            data: FakeData::load(&root.join("assets/synth")).context("assets/synth")?,
            at: Ymd {
                year: 2026,
                month: 6,
                day: 1,
            },
            wage: None,
            signer: None,
            date: None,
            roman: false,
        })
    }

    pub fn reseed(&mut self, seed: u64) {
        self.rng = seeded(seed);
        self.wage = None;
        self.signer = None;
        self.date = None;
    }

    /// 0 이상 `n` 미만의 수 하나
    pub fn index(&mut self, n: usize) -> usize {
        self.rng.random_range(0..n.max(1))
    }

    /// 서명할 사람의 이름 (이 문서에 처음 적은 이름, 없으면 새로 만든다)
    pub fn signer(&mut self) -> String {
        match &self.signer {
            Some(n) => n.clone(),
            None => self.make(Kind::Name),
        }
    }

    /// 서류에 적는 날짜. 부를 때마다 0~12일씩 뒤로 간다 ("…부터 …까지"가 앞뒤가 맞게)
    pub fn next_date(&mut self) -> Ymd {
        let d = match self.date {
            Some(d) => d.add_days(self.rng.random_range(0..=12)),
            None => Ymd {
                year: 2025,
                month: 3,
                day: 1,
            }
            .add_days(self.rng.random_range(0..=420)),
        };
        self.date = Some(d);
        d
    }

    /// 네모 글자칸 `n`개에 한 글자씩 적을 값. (정답에 적을 글, 칸에 넣을 글자)
    pub fn make_boxed(&mut self, kind: Kind, n: usize) -> Option<(String, Vec<char>)> {
        let value = self.make(kind);
        let chars: Vec<char> = value
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect();
        (!chars.is_empty() && chars.len() <= n).then_some((value, chars))
    }

    /// 기본 월급: 220만~450만 원, 만 원 단위
    fn base_wage(&mut self) -> u64 {
        if self.wage.is_none() {
            self.wage = Some(self.rng.random_range(220..=450u64) * 10_000);
        }
        self.wage.unwrap_or_default()
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items
            .get(self.rng.random_range(0..items.len().max(1)))
            .copied()
            .unwrap_or_default()
    }

    pub fn make(&mut self, kind: Kind) -> String {
        let birth = birth_date_for_age(&mut self.rng, self.at, 19, 65);
        match kind {
            Kind::Name => {
                let gender = if self.rng.random_bool(0.5) {
                    Gender::Male
                } else {
                    Gender::Female
                };
                let name = korean_name(
                    &mut self.rng,
                    &self.data.names,
                    Generation::for_birth_year(birth.year),
                    gender,
                )
                .full();
                self.signer.get_or_insert_with(|| name.clone());
                name
            }
            Kind::Rrn => rrn(&mut self.rng, birth, RrnKind::Legacy).canonical(),
            Kind::Address => {
                let style = if self.rng.random_bool(0.5) {
                    AddressStyle::Short
                } else {
                    AddressStyle::RoadOnly
                };
                korean_address(&mut self.rng, &self.data.addresses)
                    .map(|a| a.render(style))
                    .unwrap_or_default()
            }
            Kind::Phone => mobile(&mut self.rng).canonical(),
            Kind::Email => email(&mut self.rng),
            Kind::Birth => {
                if self.rng.random_bool(0.5) {
                    format!("{}. {}. {}.", birth.year, birth.month, birth.day)
                } else {
                    format!("{}년 {}월 {}일", birth.year, birth.month, birth.day)
                }
            }
            Kind::BizNo => bizno(&mut self.rng, BizKind::Individual).canonical(),
            Kind::Account => account(&mut self.rng, &self.data.banks)
                .map(|a| format!("{} {}", a.bank, a.number.canonical()))
                .unwrap_or_default(),
            Kind::Passport => korean_passport(&mut self.rng, KoreanPassport::New),
            Kind::DriverLicense => driver_license(&mut self.rng, 2019).canonical(),
            Kind::Disease => self.pick(&DISEASES).to_string(),
            Kind::Company => {
                let head = self.pick(&COMPANY_HEAD);
                format!("{head}{}", self.pick(&COMPANY_TAIL))
            }
            // 시간급 = 월급 ÷ 209시간(십 원 단위), 일급 = 시간급 × 8
            Kind::WageMonth => money(self.base_wage()),
            Kind::WageHour => money(self.base_wage() / 209 / 10 * 10),
            Kind::WageDay => money(self.base_wage() / 209 / 10 * 10 * 8),
            Kind::Allowance => money(self.rng.random_range(5..=40u64) * 10_000),
            Kind::WageTotal => {
                let extra = self.rng.random_range(10..=60u64) * 10_000;
                money(self.base_wage() + extra)
            }
            Kind::Deduction => {
                let pct = self.rng.random_range(8..=12u64);
                money(self.base_wage() / 100 * pct / 10 * 10)
            }
            Kind::NetPay => {
                let extra = self.rng.random_range(0..=30u64) * 10_000;
                money(self.base_wage() / 10 * 9 + extra)
            }
            Kind::Count => self.rng.random_range(1..=4u32).to_string(),
            Kind::Clinic => {
                let head = self.pick(&COMPANY_HEAD);
                format!("{head}{}", self.pick(&CLINIC_TAIL))
            }
            Kind::Pharmacy => format!("{}약국", self.pick(&COMPANY_HEAD)),
            Kind::Fax => format!(
                "02-{}-{:04}",
                self.rng.random_range(200..=999u32),
                self.rng.random_range(0..=9999u32)
            ),
            Kind::HireDate => format!(
                "{}. {}. {}.",
                self.rng.random_range(2012..=2024u32),
                self.rng.random_range(1..=12u32),
                self.rng.random_range(1..=28u32)
            ),
            Kind::RecentDate => {
                let d = self.next_date();
                format!("{}. {}. {}.", d.year, d.month, d.day)
            }
            Kind::RomanSurname => self.pick(&ROMAN_SURNAMES).to_string(),
            Kind::GivenName if self.roman => self.pick(&ROMAN_GIVEN).to_string(),
            Kind::GivenName => self.make(Kind::Name),
            Kind::Text(i) => self.pick(TEXTS[usize::from(i)].values).to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longer_keys_come_first() {
        let k = keys();
        assert!(k.windows(2).all(|w| w[0].0.len() >= w[1].0.len()));
        let pos = |s: &str| {
            let c: Vec<char> = s.chars().collect();
            k.iter().position(|x| x.0 == c).unwrap()
        };
        assert!(pos("전자우편주소") < pos("주소"));
        assert!(pos("휴대전화번호") < pos("전화번호"));
        assert!(pos("기본시간급") < pos("기본급"));
    }

    #[test]
    fn money_has_commas() {
        assert_eq!(money(0), "0");
        assert_eq!(money(999), "999");
        assert_eq!(money(12_340), "12,340");
        assert_eq!(money(2_850_000), "2,850,000");
        assert_eq!(Kind::WageTotal.rows(), 3);
        assert_eq!(Kind::Name.rows(), 1);
    }
}
