//! 표의 열 머리글 아래 칸의 생년월일 (팩 `[fields] column_dates`, 0.3.0).
//!
//! 생년월일 규칙은 "생년월일" 글자가 날짜 바로 앞에 있을 때만 날짜를 생년월일로 본다 (계약일·지급일과 가르기 위해서다).
//! 가족 표처럼 "생년월일"이 열 머리글이고 날짜는 그 아래 칸마다 적힌 서식에서는 날짜 앞에 키가 없어 하나도 잡지 못했다
//! (2026-12-02, API로 받은 처음 보는 서식 세트 `law_api_s5`의 긴급지원비 신청서: 가족 표의 생년월일 24개).
//!
//! 여기서는 위치로 본다: 날짜만 적힌 줄의 위쪽 같은 열에 생년월일 키만 적힌 줄(머리글)이 있고,
//! 그 사이의 같은 열에 날짜가 아닌 글이 없으면 그 날짜는 생년월일이다.

use detect_rules::date::{Ymd, validate_birth_date};
use detect_seal::FieldRegion;
use ocr::OcrPage;
use pii_core::Label;
use rulepack::KeyLabel;

/// 줄 사각형 [x0, y0, x1, y1]
fn rect(poly: &[[f32; 2]; 4]) -> [f32; 4] {
    let xs = poly.iter().map(|p| p[0]);
    let ys = poly.iter().map(|p| p[1]);
    [
        xs.clone().fold(f32::MAX, f32::min),
        ys.clone().fold(f32::MAX, f32::min),
        xs.fold(f32::MIN, f32::max),
        ys.fold(f32::MIN, f32::max),
    ]
}

fn core(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// 날짜만 적힌 글인가 (숫자와 날짜 구분 글자뿐이고 숫자가 여섯 개 이상)
fn date_only(text: &str) -> bool {
    let c = core(text);
    c.chars().all(|ch| ch.is_ascii_digit() || "년월일.-/".contains(ch))
        && c.chars().filter(char::is_ascii_digit).count() >= 6
}

/// 생년월일 키만 적힌 글인가: 앞의 번호·기호와 뒤의 괄호 덧말은 뗀다 ("⑧ 생년월일", "생년월일(외국인은 여권상)")
fn is_header(text: &str, keys: &[String]) -> bool {
    let c = core(text);
    let c = c.trim_start_matches(|ch: char| !ch.is_alphabetic() || ('①'..='⑳').contains(&ch));
    let c = c.split(['(', '（']).next().unwrap_or(c);
    keys.iter().any(|k| c == k)
}

/// 열 머리글이 생년월일인 표에서, 머리글 아래 칸에 날짜만 적힌 줄의 사각형
pub fn birth_dates(page: &OcrPage, keys: &[KeyLabel], today: Ymd) -> Vec<FieldRegion> {
    let keys: Vec<String> = keys
        .iter()
        .filter(|k| k.label == Label::BirthDate)
        .map(|k| core(&k.key))
        .collect();
    let rects: Vec<[f32; 4]> = page.lines.iter().map(|l| rect(&l.poly)).collect();
    let cx = |r: &[f32; 4]| (r[0] + r[2]) / 2.0;
    let cy = |r: &[f32; 4]| (r[1] + r[3]) / 2.0;
    let dates: Vec<bool> = page.lines.iter().map(|l| date_only(&l.text)).collect();
    let mut out = Vec::new();
    for (li, line) in page.lines.iter().enumerate() {
        if !dates[li] || !validate_birth_date(&line.text, today) {
            continue;
        }
        let r = rects[li];
        let h = (r[3] - r[1]).max(4.0);
        // 같은 열: 가로 가운데가 서로의 폭 안에서 맞는다 (머리글과 값이 모두 칸 가운데나 같은 쪽에 맞춰져 있다)
        let same_col = |o: &[f32; 4]| {
            let tol = (0.5 * (r[2] - r[0]).max(o[2] - o[0])).max(1.5 * h);
            (cx(o) - cx(&r)).abs() <= tol
        };
        // 위쪽 같은 열에서 가장 가까운, 날짜가 아닌 줄이 머리글이어야 한다
        let above = (0..page.lines.len())
            .filter(|&j| j != li && !dates[j] && cy(&rects[j]) < r[1] && same_col(&rects[j]))
            .max_by(|&a, &b| cy(&rects[a]).total_cmp(&cy(&rects[b])));
        if above.is_some_and(|j| is_header(&page.lines[j].text, &keys)) {
            out.push(FieldRegion {
                rect: [r[0] - 0.3 * h, r[1], r[2] + 0.3 * h, r[3]],
                label: Label::BirthDate,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr::OcrLine;

    /// 글자 폭 20, 높이 20
    fn line(text: &str, x: f32, y: f32) -> OcrLine {
        let n = text.chars().count() as f32;
        OcrLine {
            text: text.to_string(),
            confidence: 1.0,
            poly: [[x, y], [x + 20.0 * n, y], [x + 20.0 * n, y + 20.0], [x, y + 20.0]],
            char_boxes: Vec::new(),
        }
    }

    fn page(lines: Vec<OcrLine>) -> OcrPage {
        OcrPage {
            width: 1200,
            height: 800,
            lines,
            replaced: Vec::new(),
        }
    }

    fn keys() -> Vec<KeyLabel> {
        vec![KeyLabel {
            key: "생년월일".into(),
            label: Label::BirthDate,
        }]
    }

    const TODAY: Ymd = Ymd {
        year: 2026,
        month: 12,
        day: 1,
    };

    #[test]
    fn dates_under_a_birth_header_are_birth_dates() {
        // 열: 성명(x 100) | 생년월일(x 400) | 가입일(x 800)
        let p = page(vec![
            line("성명", 100.0, 100.0),
            line("생년월일", 400.0, 100.0),
            line("가입일", 800.0, 100.0),
            line("홍길동", 90.0, 150.0),
            line("1971년 7월 22일", 340.0, 150.0),
            line("2020. 3. 1.", 760.0, 150.0),
            line("김영희", 90.0, 200.0),
            line("1986. 8. 9.", 380.0, 200.0),
            line("2021. 5. 2.", 760.0, 200.0),
        ]);
        let found = birth_dates(&p, &keys(), TODAY);
        // 생년월일 열의 두 줄만. 가입일 열의 날짜는 아니다
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|f| f.rect[0] > 300.0 && f.rect[2] < 700.0));
    }

    #[test]
    fn a_date_under_other_text_is_not_a_birth_date() {
        // 머리글과 날짜 사이의 같은 열에 다른 글이 있다 (다른 칸의 값이다)
        let p = page(vec![
            line("생년월일", 400.0, 100.0),
            line("계약기간", 400.0, 150.0),
            line("1986. 8. 9.", 380.0, 200.0),
        ]);
        assert!(birth_dates(&p, &keys(), TODAY).is_empty());
        // 번호가 붙은 머리글과 괄호 덧말은 머리글이다. 문장 속의 키는 아니다
        assert!(is_header("⑧ 생년월일", &["생년월일".into()]));
        assert!(is_header("생년월일(여권상)", &["생년월일".into()]));
        assert!(!is_header("생년월일을 적습니다", &["생년월일".into()]));
    }
}
