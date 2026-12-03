//! OCR 품질 (PLAN.md 8단계 지표): 정답 PII 값을 OCR이 어떻게 읽었나 → CER·글자 혼동
//!
//! - 라벨에 쪽별 정답 텍스트가 없어서 쪽 전체 CER 대신 **PII 값 기준 CER**을 쓴다.
//!   CER = (바꿈 + 빠짐 + 끼어듦) / 정답 글자 수. 마스킹에 영향을 주는 글자만 재는 셈
//! - 읽은 값 = 정답 값 박스(줄이 나뉘면 여러 개)에 글자가 걸친 **OCR 줄 전체 텍스트**를 박스 순서·가로 순으로 이은 뒤,
//!   그 안에서 정답과 편집 거리가 가장 작은 부분 문자열 (semi-global 정렬 — 줄 양 끝의 키·괄호 같은 다른 글자는 비용 없음).
//!   OCR 글자 박스는 모델이 안 주면 줄 박스를 글자 수로 나눈 근사라, 글자 위치로 값만 잘라내면 이름 끝 글자가
//!   빠진 것처럼 재지는 측정 오차가 컸다 (개발용 세트 D1 인쇄 이름, 신뢰도 0.98) → 줄 고르기에만 위치를 쓴다
//! - 공백은 양쪽 모두 빼고, 전각 ASCII(`０`·`Ａ`)는 반각으로 바꿔 비교 (합성 값 일부가 전각 숫자 — 같은 글자로 봄)
//! - 측정 오차 확인 기준: D0(PDF 텍스트 레이어)는 0에 가까워야 함. 값 양 끝 글자를 틀리면 free end 때문에
//!   "빠짐"으로 덜 셀 수 있다 (낙관 쪽 오차)

use ocr::OcrPage;
use pii_core::{DocLabel, Label};

/// 정답 글자와 읽은 글자의 대응 (편집 거리 역추적)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Same(char),
    /// 정답 → 읽은 글자
    Sub(char, char),
    /// 정답 글자를 못 읽음
    Del(char),
    /// 정답에 없는 글자를 읽음
    Ins(char),
}

/// 값 하나를 OCR이 어떻게 읽었나
#[derive(Debug, Clone)]
pub struct ValueRead {
    pub span_id: u32,
    pub label: Label,
    pub hand: bool,
    /// 정답 값 (공백 제거, 전각 → 반각)
    pub truth: Vec<char>,
    /// 읽은 값 (줄 텍스트에서 정답과 가장 가까운 부분, 공백 제거)
    pub read: Vec<char>,
    /// 값 박스에 걸친 OCR 줄이 하나도 없음
    pub no_line: bool,
    /// 값 박스에 걸친 OCR 줄 번호 (`OcrPage::lines`, 박스 순서·가로 순)
    pub lines: Vec<usize>,
    /// 첫 정답 박스의 높이 (윗변·아랫변 가운데 사이 거리, 픽셀)
    pub box_h: f32,
    /// 값 박스에 걸친 OCR 줄 신뢰도의 최솟값 (줄이 없으면 None)
    pub conf: Option<f32>,
    pub ops: Vec<Op>,
}

impl ValueRead {
    pub fn edits(&self) -> usize {
        self.ops
            .iter()
            .filter(|o| !matches!(o, Op::Same(_)))
            .count()
    }

    pub fn chars(&self) -> usize {
        self.truth.len()
    }
}

/// 전각 ASCII → 반각, 공백 제거
fn fold(s: &str) -> Vec<char> {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c as u32 {
            0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            _ => c,
        })
        .collect()
}

/// 편집 거리 최소 경로 (정답 `a` → 읽은 `b`). 같은 비용이면 바꿈 > 빠짐 > 끼어듦 순으로 고른다
pub fn edit_ops(a: &[char], b: &[char]) -> Vec<Op> {
    let (n, m) = (a.len(), b.len());
    let w = m + 1;
    let mut d = vec![0usize; (n + 1) * w];
    for (i, row) in d.chunks_exact_mut(w).enumerate() {
        row[0] = i;
    }
    for (j, v) in d.iter_mut().take(w).enumerate() {
        *v = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let sub = d[(i - 1) * w + j - 1] + usize::from(a[i - 1] != b[j - 1]);
            let del = d[(i - 1) * w + j] + 1;
            let ins = d[i * w + j - 1] + 1;
            d[i * w + j] = sub.min(del).min(ins);
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        let cur = d[i * w + j];
        if i > 0 && j > 0 && cur == d[(i - 1) * w + j - 1] + usize::from(a[i - 1] != b[j - 1]) {
            ops.push(if a[i - 1] == b[j - 1] {
                Op::Same(a[i - 1])
            } else {
                Op::Sub(a[i - 1], b[j - 1])
            });
            i -= 1;
            j -= 1;
        } else if i > 0 && cur == d[(i - 1) * w + j] + 1 {
            ops.push(Op::Del(a[i - 1]));
            i -= 1;
        } else {
            ops.push(Op::Ins(b[j - 1]));
            j -= 1;
        }
    }
    ops.reverse();
    ops
}

/// `text`에서 `pat`과 편집 거리가 가장 작은 부분 문자열 [시작, 끝) (semi-global: 앞뒤 글자는 비용 없음).
/// 같은 거리면 앞쪽·짧은 쪽
pub fn best_substring(pat: &[char], text: &[char]) -> (usize, usize) {
    let (n, m) = (pat.len(), text.len());
    if n == 0 || m == 0 {
        return (0, 0);
    }
    let w = m + 1;
    // d = 거리, st = 그 경로의 시작 위치
    let mut d = vec![0usize; (n + 1) * w];
    let mut st = vec![0usize; (n + 1) * w];
    for (j, v) in st.iter_mut().take(w).enumerate() {
        *v = j;
    }
    for i in 1..=n {
        d[i * w] = i;
        st[i * w] = 0;
        for j in 1..=m {
            let cands = [
                (
                    d[(i - 1) * w + j - 1] + usize::from(pat[i - 1] != text[j - 1]),
                    st[(i - 1) * w + j - 1],
                ),
                (d[(i - 1) * w + j] + 1, st[(i - 1) * w + j]),
                (d[i * w + j - 1] + 1, st[i * w + j - 1]),
            ];
            let best = cands
                .iter()
                .min_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)))
                .copied()
                .unwrap_or((usize::MAX, 0));
            d[i * w + j] = best.0;
            st[i * w + j] = best.1;
        }
    }
    let mut end = 0;
    for j in 0..=m {
        let better = d[n * w + j] < d[n * w + end]
            || (d[n * w + j] == d[n * w + end] && j - st[n * w + j] < end - st[n * w + end]);
        if better {
            end = j;
        }
    }
    (st[n * w + end], end)
}

/// 점이 사각형(4점, 시계 방향: 왼쪽 위·오른쪽 위·오른쪽 아래·왼쪽 아래)을 넓힌 영역 안인가.
/// 윗변 u = p1−p0, 왼변 v = p3−p0 좌표계로 풀어 기울기·원근을 근사. 위아래 30%, 좌우 (높이의 30%) 여유
fn in_box(q: &[[f32; 2]; 4], x: f32, y: f32) -> bool {
    let (u, v) = (
        [q[1][0] - q[0][0], q[1][1] - q[0][1]],
        [q[3][0] - q[0][0], q[3][1] - q[0][1]],
    );
    let det = u[0] * v[1] - u[1] * v[0];
    if det.abs() < 1e-3 {
        return false;
    }
    let (px, py) = (x - q[0][0], y - q[0][1]);
    let s = (px * v[1] - py * v[0]) / det;
    let t = (u[0] * py - u[1] * px) / det;
    let ulen = u[0].hypot(u[1]).max(1.0);
    let vlen = v[0].hypot(v[1]);
    let tol_u = 0.3 * vlen / ulen;
    (-tol_u..=1.0 + tol_u).contains(&s) && (-0.3..=1.3).contains(&t)
}

/// 박스 높이: 윗변 가운데와 아랫변 가운데 사이 거리
pub fn box_height(q: &[[f32; 2]; 4]) -> f32 {
    let top = [(q[0][0] + q[1][0]) / 2.0, (q[0][1] + q[1][1]) / 2.0];
    let bot = [(q[3][0] + q[2][0]) / 2.0, (q[3][1] + q[2][1]) / 2.0];
    (bot[0] - top[0]).hypot(bot[1] - top[1])
}

/// 이 쪽에 정답 박스가 있는 span마다 OCR이 읽은 값 (`keep`이 참인 라벨만)
pub fn read_values(
    label: &DocLabel,
    page_no: u32,
    page: &OcrPage,
    keep: impl Fn(Label) -> bool,
) -> Vec<ValueRead> {
    let mut out = Vec::new();
    for s in label.spans.iter().filter(|s| keep(s.label)) {
        let boxes: Vec<&[[f32; 2]; 4]> = label
            .boxes
            .iter()
            .filter(|b| b.page == page_no && b.span_id == Some(s.id))
            .map(|b| &b.poly)
            .collect();
        let Some(first) = boxes.first() else {
            continue;
        };
        // 값 박스에 글자 중심이 하나라도 든 OCR 줄: (박스 번호, 줄 왼쪽 x, 줄 번호)
        let mut lines: Vec<(usize, f32, usize)> = page
            .lines
            .iter()
            .enumerate()
            .filter_map(|(li, l)| {
                let bi = boxes.iter().position(|q| {
                    l.char_boxes
                        .iter()
                        .any(|b| in_box(q, (b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0))
                })?;
                Some((bi, l.poly[0][0], li))
            })
            .collect();
        lines.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let conf = lines
            .iter()
            .map(|(_, _, li)| page.lines[*li].confidence)
            .reduce(f32::min);
        let text: Vec<char> = lines
            .iter()
            .flat_map(|(_, _, li)| fold(&page.lines[*li].text))
            .collect();
        let truth = fold(&s.value);
        let (a, b) = best_substring(&truth, &text);
        let read = text[a..b].to_vec();
        let ops = edit_ops(&truth, &read);
        out.push(ValueRead {
            span_id: s.id,
            label: s.label,
            hand: s.hand,
            truth,
            read,
            no_line: lines.is_empty(),
            lines: lines.iter().map(|x| x.2).collect(),
            box_h: box_height(first),
            conf,
            ops,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    fn ops(a: &str, b: &str) -> Vec<Op> {
        edit_ops(&c(a), &c(b))
    }

    #[test]
    fn edit_ops_finds_substitution_deletion_insertion() {
        assert_eq!(
            ops("010", "0I0"),
            vec![Op::Same('0'), Op::Sub('1', 'I'), Op::Same('0')]
        );
        assert_eq!(ops("가나", "가"), vec![Op::Same('가'), Op::Del('나')]);
        assert_eq!(
            ops("12", "1x2"),
            vec![Op::Same('1'), Op::Ins('x'), Op::Same('2')]
        );
        assert_eq!(ops("", "ab").len(), 2);
        assert!(ops("abc", "abc").iter().all(|o| matches!(o, Op::Same(_))));
    }

    #[test]
    fn best_substring_skips_line_ends_for_free() {
        let t = c("대표자:김혜진(인)");
        let (a, b) = best_substring(&c("김혜진"), &t);
        assert_eq!(t[a..b], c("김혜진")[..]);
        // 값을 틀리게 읽어도 그 자리를 고름
        let t = c("월급(1.800,000)won");
        let (a, b) = best_substring(&c("1,800,000"), &t);
        assert_eq!(t[a..b], c("1.800,000")[..]);
        assert_eq!(best_substring(&c("abc"), &[]), (0, 0));
    }

    #[test]
    fn fold_makes_fullwidth_ascii_halfwidth() {
        assert_eq!(fold("０１０－１２ Ａ"), c("010-12A"));
        assert_eq!(fold("김 철수"), c("김철수"));
    }

    #[test]
    fn in_box_accepts_inside_with_tolerance_and_rejects_neighbor_lines() {
        // 가로 200 × 높이 20 박스
        let q = [
            [100.0, 100.0],
            [300.0, 100.0],
            [300.0, 120.0],
            [100.0, 120.0],
        ];
        assert!(in_box(&q, 200.0, 110.0));
        assert!(in_box(&q, 97.0, 110.0)); // 왼쪽 여유 6px 안
        assert!(!in_box(&q, 90.0, 110.0));
        assert!(!in_box(&q, 200.0, 135.0)); // 아래 줄
        assert!((box_height(&q) - 20.0).abs() < 1e-4);
    }
}
