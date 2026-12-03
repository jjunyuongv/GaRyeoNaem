//! 끊겨 읽힌 주소의 앞부분 찾기 (팩 `[name_filter] address_head`).
//!
//! 손글씨 주소는 OCR이 낱말마다 다른 줄로 읽는다: "주소서울" / "영등포구" / "디지털316,587".
//! NER은 "영등포구"나 "성남시"부터 잡거나 아예 못 잡아서 맨 앞의 시·도 이름("서울", "경기")이 드러났다
//! (API로 받은 서식 세트 law_api_s5 손글씨 판, 주소 11건).
//!
//! 쪽 글에서 같은 행의 OCR 줄은 탭으로, 다른 행은 줄바꿈으로 이어져 있다.

/// 시·도 이름 (짧은 꼴). "서울특별시", "경기도", "전남광주통합특별시"는 이 이름으로 시작한다
pub const REGIONS: [&str; 20] = [
    "서울", "부산", "대구", "인천", "광주", "대전", "울산", "세종", "경기", "강원", "충북", "충남",
    "전북", "전남", "경북", "경남", "제주", "충청", "전라", "경상",
];

fn hangul(c: char) -> bool {
    ('가'..='힣').contains(&c)
}

fn starts_with(chars: &[char], word: &str) -> bool {
    let mut it = chars.iter();
    word.chars().all(|w| it.next() == Some(&w))
}

/// 낱말 `chars[b..e]` 안에서 시·도 이름이 시작하는 자리 (`limit` 앞에서만 찾는다).
///
/// - 시·도 이름부터 낱말 끝까지가 한글이고, 이름뿐이거나 시·군·구·도로 끝나야 한다 ("서울", "경기도", "경기성남시").
///   "대전화"처럼 다른 낱말의 일부는 아니다
/// - 이름 앞에 다른 한글이 붙어 있으면 칸 이름의 끝("주소", "소재지", "거주지", "근무처")일 때만 받는다.
///   "해운대구"의 "대구"는 시·도 이름이 아니다
fn region_at(chars: &[char], b: usize, e: usize, limit: usize) -> Option<usize> {
    (b..limit.min(e)).find(|&i| {
        let rest = &chars[i..e];
        let Some(name) = REGIONS.iter().find(|r| starts_with(rest, r)) else {
            return false;
        };
        let n = name.chars().count();
        let tail_ok = rest.len() <= 10
            && rest.iter().all(|&c| hangul(c))
            && (rest.len() == n || matches!(rest[rest.len() - 1], '시' | '군' | '구' | '도'));
        let before_ok = i == b || !hangul(chars[i - 1]) || matches!(chars[i - 1], '소' | '지' | '처');
        tail_ok && before_ok
    })
}

/// 한글 2~5자이고 시·군·구로 끝나는 낱말인가 ("성남시", "해운대구")
fn district(tok: &[char]) -> bool {
    (2..=5).contains(&tok.len())
        && tok.iter().all(|&c| hangul(c))
        && matches!(tok[tok.len() - 1], '시' | '군' | '구')
}

fn token_start(chars: &[char], mut p: usize) -> usize {
    while p > 0 && !chars[p - 1].is_whitespace() {
        p -= 1;
    }
    p
}

fn token_end(chars: &[char], mut p: usize) -> usize {
    while p < chars.len() && !chars[p].is_whitespace() {
        p += 1;
    }
    p
}

/// NER이 잡은 주소의 시작을 앞으로 넓힌다: 같은 행에서 바로 앞에 놓인 시·군·구 낱말과 시·도 이름까지.
/// 칸 이름("주소")은 넣지 않는다. 넓힐 것이 없으면 `start` 그대로
pub fn head(chars: &[char], start: usize) -> usize {
    let mut s = start.min(chars.len());
    // 낱말 가운데에서 시작했으면 ("경기성남|시") 그 낱말부터 본다
    let t = token_start(chars, s);
    if t < s {
        let te = token_end(chars, s);
        if let Some(p) = region_at(chars, t, te, s) {
            return p;
        }
        if district(&chars[t..te]) {
            s = t;
        }
    }
    // 앞 낱말: 시·도 이름이면 거기서 끝내고, 시·군·구 낱말이면 넣고 한 번 더 본다.
    // 한 글자 낱말은 둘까지 건너뛴다 (손글씨 획 조각이 "뷰", "운" 같은 줄로 읽혀 사이에 낀다)
    let mut cur = s;
    let (mut words, mut noise) = (0, 0);
    while words < 2 && noise <= 2 {
        let mut e = cur;
        while e > 0 && matches!(chars[e - 1], ' ' | '\t') && cur - e < 3 {
            e -= 1;
        }
        if e == cur || e == 0 {
            break;
        }
        let b = token_start(chars, e);
        if b == e {
            break;
        }
        if let Some(p) = region_at(chars, b, e, e) {
            return p;
        }
        if e - b == 1 {
            noise += 1;
        } else if district(&chars[b..e]) {
            words += 1;
            s = b;
        } else {
            break;
        }
        cur = b;
    }
    s
}

/// 주소의 끝을 뒤로 넓힌다: 번지에 붙은 "번길…"("문화서로4" + "번길61")과 쉼표 뒤의 호수(", 339호").
/// 규칙이나 NER이 번지에서 끊어 꼬리가 드러난 것을 덮는다. 넓힐 것이 없으면 `end` 그대로
pub fn tail(chars: &[char], end: usize) -> usize {
    let mut e = end.min(chars.len());
    if starts_with(&chars[e..], "번길") {
        let te = token_end(chars, e);
        if te - e <= 8 {
            e = te;
        }
    }
    let mut p = e;
    if matches!(chars.get(p), Some(',' | '，')) {
        p += 1;
        if chars.get(p) == Some(&' ') {
            p += 1;
        }
        let d0 = p;
        while p - d0 < 4 && chars.get(p).is_some_and(|c| c.is_ascii_digit()) {
            p += 1;
        }
        if p > d0 {
            if matches!(chars.get(p), Some('호' | '층' | '동')) {
                p += 1;
            }
            if chars.get(p).is_none_or(|c| c.is_whitespace() || matches!(c, ')' | '）')) {
                e = p;
            }
        }
    }
    e
}

/// 주소 칸 이름 바로 뒤에서 시·도 이름으로 시작하고, 같은 행에 낱말마다 끊겨 이어지는 주소를 찾는다.
/// "주소서울\t영등포구\t디지털316,587" → "서울"부터 "587"까지. 돌려주는 것은 글자 위치 `(시작, 끝)`
///
/// 받는 모양: 시·도 이름, 시·군·구 낱말 하나나 둘, 그 뒤 낱말 셋까지 (숫자가 둘 넘게 든 낱말에서 끝낸다 — 번지).
/// 번지 뒤에 "587호"처럼 숫자와 호·층·동만 있는 낱말이 하나 더 있으면 넣는다
pub fn broken_rows(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut p = 0;
    while p < chars.len() {
        if chars[p].is_whitespace() {
            p += 1;
            continue;
        }
        let e = token_end(chars, p);
        let found = region_at(chars, p, e, e).filter(|&i| after_address_key(chars, i));
        if let Some(end) = found.and_then(|_| pieces(chars, e)) {
            out.push((found.unwrap_or(p), end));
            p = end;
        } else {
            p = e;
        }
    }
    out
}

/// `i` 바로 앞(같은 행, 12자 안)에 주소 칸 이름이 있는가
fn after_address_key(chars: &[char], i: usize) -> bool {
    let mut near: Vec<char> = chars[..i]
        .iter()
        .rev()
        .take_while(|&&c| c != '\n')
        .filter(|c| !c.is_whitespace())
        .take(12)
        .copied()
        .collect();
    near.reverse();
    let s: String = near.into_iter().collect();
    ["주소", "소재지", "거주지"].iter().any(|k| s.contains(k))
}

/// 시·도 낱말 끝 `from` 뒤로 이어지는 주소 낱말들의 끝. 시·군·구 낱말이 없거나 번지가 없으면 `None`
fn pieces(chars: &[char], from: usize) -> Option<usize> {
    let next = |p: usize| -> Option<(usize, usize)> {
        let mut b = p;
        while b < chars.len() && matches!(chars[b], ' ' | '\t') && b - p < 3 {
            b += 1;
        }
        let e = token_end(chars, b);
        (b > p && e > b).then_some((b, e))
    };
    let digits = |b: usize, e: usize| chars[b..e].iter().filter(|c| c.is_ascii_digit()).count();
    let mut p = from;
    let mut districts = 0;
    while districts < 2 {
        match next(p) {
            Some((b, e)) if district(&chars[b..e]) => {
                p = e;
                districts += 1;
            }
            _ => break,
        }
    }
    if districts == 0 {
        return None;
    }
    for _ in 0..3 {
        let (b, e) = next(p)?;
        // 쌍점이 든 낱말은 다른 칸 이름이다 ("전화:")
        if chars[b..e].contains(&':') {
            return None;
        }
        p = e;
        if digits(b, e) >= 2 {
            // 번지 뒤의 "587호", "3층"
            if let Some((b2, e2)) = next(p) {
                let unit = chars[b2..e2]
                    .iter()
                    .all(|&c| c.is_ascii_digit() || matches!(c, '호' | '층' | '동' | '-' | ','));
                if unit && digits(b2, e2) >= 1 {
                    p = e2;
                }
            }
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cs(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    fn head_text(text: &str, from: &str) -> String {
        let c = cs(text);
        let start = text.find(from).map(|b| text[..b].chars().count()).unwrap();
        c[head(&c, start)..].iter().collect()
    }

    #[test]
    fn head_reaches_province_but_not_key() {
        assert_eq!(head_text("주소경기도 수원시영통구 동수원 388", "수원시"), "경기도 수원시영통구 동수원 388");
        assert_eq!(head_text("주소대구 중구 동성 56", "중구"), "대구 중구 동성 56");
        assert_eq!(head_text("주소경기도\t화성시\t효행구", "화성시"), "경기도\t화성시\t효행구");
        assert_eq!(head_text("경기성남시\t분당구 돌마 569", "시\t분당구"), "경기성남시\t분당구 돌마 569");
        // 시·군·구 낱말을 넘어 시·도 이름까지
        assert_eq!(head_text("부산 해운대구 해운대로 887", "해운대로"), "부산 해운대구 해운대로 887");
    }

    #[test]
    fn head_skips_one_char_noise() {
        assert_eq!(
            head_text("주소(영문)\t경기\t성남시\t뷰\t운\t분당구\t서판교로3번길15", "분당구"),
            "경기\t성남시\t뷰\t운\t분당구\t서판교로3번길15"
        );
        // 조각만 있고 주소 낱말이 없으면 그대로
        assert_eq!(head_text("가\t나\t분당구 판교로 1", "분당구"), "분당구 판교로 1");
    }

    #[test]
    fn tail_takes_unit_and_beongil() {
        let t = |text: &str, upto: &str| -> String {
            let c = cs(text);
            let end = text.find(upto).map(|b| text[..b].chars().count()).unwrap() + upto.chars().count();
            c[..tail(&c, end)].iter().collect()
        };
        assert_eq!(t("서울 중구 마장3 92-3, 339\n피해자", "92-3"), "서울 중구 마장3 92-3, 339");
        assert_eq!(t("인천광역시남동구문화서로4번길이\n다음", "서로4"), "인천광역시남동구문화서로4번길이");
        assert_eq!(t("서울 중구 마장로 92, 3층 (필동)", "92"), "서울 중구 마장로 92, 3층");
        // 쉼표 뒤가 호수가 아니면 그대로
        assert_eq!(t("서울 중구 마장로 92, 전화 02-123", "92"), "서울 중구 마장로 92");
        assert_eq!(t("서울 중구 마장로 92, 20251203", "92"), "서울 중구 마장로 92");
    }

    #[test]
    fn head_leaves_other_words() {
        // 앞 낱말이 주소가 아니면 그대로
        assert_eq!(head_text("근무지 분당구 판교로 1", "분당구"), "분당구 판교로 1");
        // "해운대구"의 "대구"에서 시작하지 않는다
        assert_eq!(head_text("해운대구 해운대로 887", "해운대로"), "해운대구 해운대로 887");
        // 다른 행은 넘지 않는다
        assert_eq!(head_text("서울\n중구 동성 56", "중구"), "중구 동성 56");
        assert_eq!(head_text("최대전화 중구 동성 56", "중구"), "중구 동성 56");
    }

    fn rows(text: &str) -> Vec<String> {
        let c = cs(text);
        broken_rows(&c).into_iter().map(|(a, b)| c[a..b].iter().collect()).collect()
    }

    #[test]
    fn broken_rows_after_address_key() {
        assert_eq!(
            rows("제출인\n주소서울\t영등포구\t디지털316,587\n담당업무"),
            vec!["서울\t영등포구\t디지털316,587"]
        );
        assert_eq!(
            rows("주소부산\t해운대구\t해운대내887, 173호\t전화번호(휴대전화)이0-6485-9582"),
            vec!["부산\t해운대구\t해운대내887, 173호"]
        );
        assert_eq!(rows("주 소\t경기도\t화성시\t병점구\t동탄지성로82"), vec!["경기도\t화성시\t병점구\t동탄지성로82"]);
    }

    #[test]
    fn broken_rows_need_key_district_and_number() {
        // 주소 칸 이름이 없다
        assert!(rows("본사 서울\t영등포구\t디지털316").is_empty());
        // 시·군·구 낱말이 없다
        assert!(rows("주소서울\t전화번호 010-1234-5678").is_empty());
        // 번지가 없다
        assert!(rows("주소서울\t영등포구\n다음 줄 12345").is_empty());
    }
}
