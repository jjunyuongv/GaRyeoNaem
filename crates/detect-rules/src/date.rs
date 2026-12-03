//! 날짜 검증기 (`validator = "date"`)와 부분 가림 주민·외국인등록번호의 앞자리 날짜 검사
//!
//! - 형식: `YYYY.MM.DD`, `YYYY-M-D`, `YYYY/MM/DD`, `YYYY년 M월 D일`, `YY.MM.DD`, `YYMMDD`
//!   (구분자 `.`·`-`·`/`는 같은 것 하나로, 끝 `.` 허용). 외국인 양식 `DD/MM/YYYY`(·`MM/DD/YYYY`)도 받는다 —
//!   기존 생년월일 키 패턴(0.1.0)이 잡던 형식이라 빼면 재현율이 떨어짐
//! - 실제 있는 날짜(윤년 포함)이고 [`BIRTH_MIN_YEAR`]년 이후 ~ 오늘로부터 [`BIRTH_MIN_AGE`]년 전까지만 통과
//! - 두 자리 연도는 1900년대·2000년대 중 하나라도 맞으면 통과 (유출 방지 우선)
//! - 자리마다 "가려졌을 수 있는" 날짜([`masked_birth_ok`])로 일반화해 부분 가림 번호도 같은 로직으로 검사

use std::time::{SystemTime, UNIX_EPOCH};

/// 생년월일로 인정하는 가장 이른 해 (앱 상수 — 팩 인자 기능은 아직 없음)
pub const BIRTH_MIN_YEAR: u32 = 1900;
/// 생년월일로 인정하는 최소 나이: 오늘로부터 이 햇수 전까지 (앱 상수)
pub const BIRTH_MIN_AGE: u32 = 13;

/// 연·월·일
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ymd {
    pub year: u32,
    pub month: u32,
    pub day: u32,
}

pub fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// 1970-01-01부터 날 수 → 연·월·일 (그레고리력, Howard Hinnant의 civil_from_days)
fn civil_from_days(z: i64) -> Ymd {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = (yoe + era * 400 + i64::from(month <= 2)) as u32;
    Ymd { year, month, day }
}

/// 오늘 날짜 (한국 시간). 시계를 못 읽으면 1970-01-01 → 범위가 좁아져 덜 가리게 되지 않도록 쓰는 쪽에서 주의
pub fn today_kst() -> Ymd {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    civil_from_days((secs + 9 * 3600).div_euclid(86_400))
}

/// 생년월일로 가능한 가장 늦은 날 (오늘에서 [`BIRTH_MIN_AGE`]년 전, 2월 29일 → 2월 28일)
fn latest_birth(today: Ymd) -> Ymd {
    let year = today.year.saturating_sub(BIRTH_MIN_AGE);
    Ymd {
        year,
        month: today.month,
        day: today.day.min(days_in_month(year, today.month)),
    }
}

/// 실제 있는 날짜이고 생년월일 범위 안인가
pub fn birth_ok(d: Ymd, today: Ymd) -> bool {
    (1..=12).contains(&d.month)
        && d.day >= 1
        && d.day <= days_in_month(d.year, d.month)
        && d.year >= BIRTH_MIN_YEAR
        && d <= latest_birth(today)
}

/// 두 자리 칸 하나: 숫자이거나 가려진 자리(`None`)
type Cell = [Option<u32>; 2];

fn cell_matches(n: u32, c: Cell) -> bool {
    let fits = |want: Option<u32>, got: u32| want.is_none_or(|w| w == got);
    fits(c[0], n / 10) && fits(c[1], n % 10)
}

/// 자리마다 가려졌을 수 있는 `YYMMDD`가 생년월일로 가능한가.
/// 연도 두 자리는 보여야 하고(`yy`), 세기는 `centuries` 중 하나. 가려진 월·일 자리는 맞는 값이 하나라도 있으면 통과
pub fn masked_birth_ok(yy: u32, centuries: &[u32], mm: Cell, dd: Cell, today: Ymd) -> bool {
    centuries.iter().any(|c| {
        let year = c + yy;
        (1..=12u32).filter(|m| cell_matches(*m, mm)).any(|month| {
            (1..=31u32)
                .filter(|d| cell_matches(*d, dd))
                .any(|day| birth_ok(Ymd { year, month, day }, today))
        })
    })
}

const CENTURIES: [u32; 2] = [1900, 2000];

/// 두 자리 연도면 두 세기 모두 시도
fn ok_any_century(y: u32, y_digits: usize, month: u32, day: u32, today: Ymd) -> bool {
    if y_digits == 2 {
        CENTURIES.iter().any(|c| {
            birth_ok(
                Ymd {
                    year: c + y,
                    month,
                    day,
                },
                today,
            )
        })
    } else {
        y_digits == 4
            && birth_ok(
                Ymd {
                    year: y,
                    month,
                    day,
                },
                today,
            )
    }
}

/// 숫자 묶음 (값, 자릿수)
fn num(s: &str) -> Option<(u32, usize)> {
    let n = s.chars().count();
    (n > 0 && n <= 4 && s.chars().all(|c| c.is_ascii_digit()))
        .then(|| s.parse().ok().map(|v| (v, n)))
        .flatten()
}

/// 날짜 문자열이 생년월일로 가능한가 (형식은 모듈 설명)
pub fn validate_birth_date(v: &str, today: Ymd) -> bool {
    let s: String = v.chars().filter(|c| !c.is_whitespace()).collect();
    // YYMMDD
    if s.len() == 6 && s.chars().all(|c| c.is_ascii_digit()) {
        let n = |i: usize| s[i..i + 2].parse::<u32>().unwrap_or(0);
        return ok_any_century(n(0), 2, n(2), n(4), today);
    }
    // YYYY년 M월 D일
    if let Some((y, rest)) = s.split_once('년')
        && let Some((m, d)) = rest.split_once('월')
    {
        let d = d.strip_suffix('일').unwrap_or(d);
        return match (num(y), num(m), num(d)) {
            (Some((y, yn)), Some((m, mn)), Some((d, dn))) if mn <= 2 && dn <= 2 => {
                ok_any_century(y, yn, m, d, today)
            }
            _ => false,
        };
    }
    // 구분자 하나로 세 묶음
    let s = s.strip_suffix('.').unwrap_or(&s);
    let Some(sep) = s.chars().find(|c| matches!(c, '.' | '-' | '/')) else {
        return false;
    };
    let parts: Vec<&str> = s.split(sep).collect();
    let [a, b, c] = parts[..] else { return false };
    let (Some((a, an)), Some((b, bn)), Some((c, cn))) = (num(a), num(b), num(c)) else {
        return false;
    };
    if bn > 2 {
        return false;
    }
    match (an, cn) {
        // YYYY.MM.DD / YY.MM.DD
        (4 | 2, 1 | 2) => ok_any_century(a, an, b, c, today),
        // DD/MM/YYYY 또는 MM/DD/YYYY (외국인 양식)
        (1 | 2, 4) if sep != '-' => {
            ok_any_century(c, 4, b, a, today) || ok_any_century(c, 4, a, b, today)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TODAY: Ymd = Ymd {
        year: 2026,
        month: 11,
        day: 14,
    };

    fn ok(v: &str) -> bool {
        validate_birth_date(v, TODAY)
    }

    #[test]
    fn civil_from_days_known_values() {
        assert_eq!(
            civil_from_days(0),
            Ymd {
                year: 1970,
                month: 1,
                day: 1
            }
        );
        // 2000-02-29 = 11016일, 2026-11-14 = 20771일
        assert_eq!(
            civil_from_days(11_016),
            Ymd {
                year: 2000,
                month: 2,
                day: 29
            }
        );
        assert_eq!(civil_from_days(20_771), TODAY);
    }

    #[test]
    fn accepts_listed_formats() {
        for v in [
            "1990.03.07",
            "1990. 3. 7.",
            "1990-3-7",
            "1990/03/07",
            "1990년 3월 7일",
            "1990년3월7일",
            "90.03.07",
            "900307",
            "07/03/1990",
            "2000.02.29",
            "2013.11.14",
        ] {
            assert!(ok(v), "{v}");
        }
    }

    #[test]
    fn rejects_bad_dates_and_out_of_range() {
        for v in [
            "1990.02.30",  // 없는 날
            "1900.02.29",  // 1900년은 윤년 아님
            "1899.12.31",  // 1900년 전
            "2013.11.15",  // 13년이 안 됨
            "2025. 6. 5.", // 계약일 같은 최근 날짜
            "901307",      // 13월
            "1990.3",      // 묶음 둘
            "1990-03/07",  // 구분자 섞임
            "12345678",    // 형식 아님
            "1990년 3월",
        ] {
            assert!(!ok(v), "{v}");
        }
    }

    #[test]
    fn two_digit_year_tries_both_centuries() {
        // 05.06.07 → 1905년이면 통과 (2005년은 13년이 안 됐어도 다른 세기로 통과 — 유출 방지 우선)
        assert!(ok("05.06.07"));
        // 2월 29일: 1900년(평년)·2000년(윤년) 중 2000년으로 통과
        assert!(ok("000229"));
        assert!(!ok("010229"));
    }

    #[test]
    fn masked_cells_need_one_valid_fill() {
        let d = |a: u32, b: u32| [Some(a), Some(b)];
        // 90-**-** → 맞는 월·일이 있음
        assert!(masked_birth_ok(
            90,
            &[1900],
            [None, None],
            [None, None],
            TODAY
        ));
        // 월 1* → 10~12월, 일 3* → 30·31일
        assert!(masked_birth_ok(
            90,
            &[1900],
            [Some(1), None],
            [Some(3), None],
            TODAY
        ));
        // 월 2* → 20~29월은 없음
        assert!(!masked_birth_ok(
            90,
            &[1900],
            [Some(2), None],
            [None, None],
            TODAY
        ));
        // 2월 3*일은 없음
        assert!(!masked_birth_ok(
            90,
            &[1900],
            d(0, 2),
            [Some(3), None],
            TODAY
        ));
        // 2020년생 → 13년이 안 됨
        assert!(!masked_birth_ok(20, &[2000], d(0, 1), d(0, 1), TODAY));
    }
}
