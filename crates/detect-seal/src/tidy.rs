//! 마스크 사각형 마지막 정리 (팩 `[mask] tidy`, 0.3.0): 앞 단계는 모두 사각형을 더하기만 해서 값 하나에 사각형이
//! 4~6개 겹치고, 좌우 여백이 앞 글자(키의 마지막 글자)를 덮고, 글씨가 없는 곳에도 사각형이 남았다
//! (채점 30쪽 `data/test_p030_check30`의 표시 375개: 너무 넓게 217, 가리면 안 되는 곳 144).
//!
//! 순서:
//! 1. 탐지가 덮은 자리에 얹힌 짐작 사각형(빈 값·서명 줄 이름·전화 칸·필드·잉크·줄 메움)은 탐지와 겹치는 부분을 잘라 낸다.
//!    키에서 오른쪽으로 잡는 칸(빈 값·서명 줄 이름·전화 칸)은 탐지 왼쪽에 남는 조각이 키 글자라서 버린다
//! 2. 짐작 사각형 가운데 가는 조각(표의 세로선), 적힌 것이 없는 것, 인쇄 글자만 든 빈 값 칸을 버린다
//! 3. 같은 행에서 겹치거나 맞닿은 사각형을 하나로 합친다 (높이가 비슷할 때만 — 기울어진 줄의 조각은 그대로)
//! 4. 좌우 끝을 글자 사이 빈틈에 맞춘다: 끝이 빈 곳이면 첫 잉크까지 줄이고, 글자를 가로지르면 그 글자가 대부분
//!    밖에 있을 때(남의 글자)는 다음 빈틈으로 물리고, 대부분 안에 있을 때(값의 글자)는 글자 끝까지 넓힌다
//! 5. 다시 합치고, 다른 사각형 안에 든 사각형을 버린다

use crate::joint::{Joint, REACH_G, SIGN_REACH_G};
use crate::tight::{Marks, MIN_PIXELS};

/// 사각형이 어디서 나왔는지 (정리할 때 다루는 방법이 다르다)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TidyKind {
    /// 규칙·NER·SLM 탐지, 사용자 입력 글 — OCR 글자 박스에서 나온 값
    Det,
    /// 필드 영역 (OCR 글자 박스)
    Field,
    /// 손글씨 잉크
    Ink,
    /// 빈 값 칸
    Empty,
    /// 서명 줄 이름
    SignName,
    /// 손글씨 전화 칸
    PhoneCell,
    /// 줄 메움
    Fill,
    /// 서명란
    Sign,
}

impl TidyKind {

    /// 키에서 오른쪽으로 잡는 칸: 탐지 왼쪽에 남는 조각은 키 글자다
    fn from_key(self) -> bool {
        matches!(
            self,
            TidyKind::Empty | TidyKind::SignName | TidyKind::PhoneCell
        )
    }

    /// 합친 사각형의 출처로 남길 순서 (작을수록 먼저)
    fn rank(self) -> u8 {
        match self {
            TidyKind::Det => 0,
            TidyKind::Field => 1,
            TidyKind::Sign => 2,
            TidyKind::SignName => 3,
            TidyKind::Ink => 4,
            TidyKind::PhoneCell => 5,
            TidyKind::Empty => 6,
            TidyKind::Fill => 7,
        }
    }
}

/// 같은 행으로 보는 세로 겹침 (낮은 쪽 높이 대비)
const ROW_OVERLAP: f32 = 0.5;
/// 합칠 때 세로 겹침 (낮은 쪽 높이 대비) — 기울어진 줄의 조각은 서로 어긋나 있어 합치지 않는다
const MERGE_OVERLAP: f32 = 0.8;
/// 합칠 때 높이 비 한도 (큰 쪽 / 작은 쪽)
const MERGE_H_RATIO: f32 = 1.5;
/// 맞닿았다고 보는 가로 틈 (G 배수)
const TOUCH_G: f32 = 0.15;
/// 이보다 좁은 짐작 사각형은 버린다 (G 배수) — 표 선·잡티
const SLIVER_W_G: f32 = 0.9;
/// 키에서 오른쪽으로 잡는 칸(빈 값·서명 줄 이름·전화 칸)은 이보다 좁으면 버린다 (G 배수)
const KEY_CELL_W_G: f32 = 1.5;
/// 이보다 낮은 짐작 사각형은 버린다 (G 배수) — 줄표·밑줄
const SLIVER_H_G: f32 = 0.6;
/// 폭이 G × 1.2 미만이고 높이가 폭의 이 배수를 넘으면 세로 띠 (표의 세로선)
const STRIP_RATIO: f32 = 1.8;
/// 서명란 폭의 이 비율 넘게 이름 탐지 하나가 덮고 있으면 서명란이 아니라 읽힌 이름으로 본다
const SIGN_COVERED: f32 = 0.8;
/// 짐작 사각형이 탐지보다 이 배수 넘게 높으면 여러 행에 걸친 칸으로 본다
const TALL_RATIO: f32 = 1.6;
/// 줄 높이의 이 비율 넘게 칸 안에 있어야 그 칸의 줄이다
const ROW_IN: f32 = 0.7;
/// 빈 값 칸이 표준 줄 높이의 이 배수보다 높으면 여러 줄에 걸친 칸이다
const ROWS_MIN_H: f32 = 2.0;
/// 짐작 사각형 안에 적힌 범위의 넓이가 이보다 작으면 버린다 (G² 배수)
const TINY_AREA_G2: f32 = 1.5;
/// 짐작 사각형을 탐지로 자를 때, 탐지 위아래로 나와도 되는 한도 (탐지 높이 대비)
const CUT_TOL: f32 = 0.15;
/// 잘린 조각·빈 값 칸을 적힌 범위로 줄일 때 여백 (G 배수)
const TIGHT_PAD_G: f32 = 0.2;
/// 다른 사각형 안에 이 비율 넘게 들어 있으면 큰 쪽에 넣는다 (옆으로 나온 만큼 큰 쪽을 넓힘)
const INSIDE: f32 = 0.7;
/// 이 비율 넘게 들어 있으면 그냥 버린다
const INSIDE_ALL: f32 = 0.97;
/// 큰 쪽에 넣을 때 작은 쪽이 위아래로 나와도 되는 한도 (큰 쪽 높이 대비)
const INSIDE_Y_TOL: f32 = 0.05;
/// 끝을 가로지르는 글자가 남의 글자인 조건: 밖으로 G × 0.3 이상, 안으로 G × 0.5 이하
const FOREIGN_OUT_G: f32 = 0.3;
const FOREIGN_IN_G: f32 = 0.5;
/// 위아래를 적힌 범위에 맞출 때의 여백 (G 배수)
const V_PAD_G: f32 = 0.35;
/// 한 글자 안의 빈틈으로 보는 폭 (G 배수)
pub(crate) const GLYPH_GAP_G: f32 = 0.14;
/// 끝에 걸친 덩어리 폭이 이 이하면 표 선 찌꺼기로 본다 (G 배수)
const THIN_G: f32 = 0.15;
/// 값의 글자로 보고 넓히는 한도 (G 배수)
const EXTEND_G: f32 = 0.6;
/// 글자 하나를 따라가는 한도 (G 배수) — 이보다 길게 이어지면 밑줄·긴 획이라 건드리지 않는다
const BLOB_G: f32 = 1.5;
/// 남의 글자를 건너뛰어 끝을 안쪽으로 물릴 수 있는 한도 (G 배수). 탐지 사각형은 글자 박스에 줄 높이의 0.3배 여백을
/// 붙인 것이라, 이보다 많이 물려야 하면 건너뛰는 것이 값의 글자일 수 있다
const SKIP_IN_G: f32 = 0.9;
/// 합칠 때 위아래 끝이 어긋나도 되는 한도 (낮은 쪽 높이 대비) — 기울어진 줄의 조각을 합치면 위아래로 부푼다
const MERGE_ALIGN: f32 = 0.12;
/// 끝과 잉크 사이 여백 (G 배수). 0.1은 채점의 정답 박스(글자 둘레 여백 포함) 덮임 90%를 못 넘겼다
pub(crate) const EDGE_PAD_G: f32 = 0.25;

fn width(r: &[f32; 4]) -> f32 {
    (r[2] - r[0]).max(0.0)
}

fn height(r: &[f32; 4]) -> f32 {
    (r[3] - r[1]).max(0.0)
}

fn area(r: &[f32; 4]) -> f32 {
    width(r) * height(r)
}

/// 세로 겹침 / 낮은 쪽 높이
fn v_overlap(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let o = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    o / height(a).min(height(b)).max(1.0)
}

/// 가로 틈 (겹치면 음수)
fn x_gap(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    a[0].max(b[0]) - a[2].min(b[2])
}

fn inter(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let w = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let h = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    w * h
}

/// 두 사각형을 하나로 만드는 방법
#[derive(Clone, Copy)]
enum Join {
    /// 둘을 감싸는 사각형
    Union,
    /// 큰 쪽을 좌우로만 넓힘
    WidenX,
    /// 작은 쪽을 버림
    Drop,
}

#[derive(Clone, Copy)]
struct Item {
    idx: usize,
    kind: TidyKind,
    r: [f32; 4],
}

impl Marks {
    /// `r` 안에서 적힌 것의 경계. `skip_printed`면 인쇄 OCR 줄 박스 안의 잉크는 세지 않는다 — 숫자가 둘 이상 든 줄은
    /// 또렷하게 읽혔어도 적힌 값이라 센다 ("(휴대전화번호)이0-4/23-6491": 손글씨 번호를 규칙이 놓친 줄).
    /// 적힌 것이 없으면 None
    fn ink_bounds(&self, r: &[f32; 4], skip_printed: bool) -> Option<[f32; 4]> {
        self.ink_bounds_opt(r, skip_printed, false)
    }

    /// [`Marks::ink_bounds`]와 같되 `skip_notes`면 괄호 덧말·안내문 줄 안의 잉크도 세지 않는다
    fn ink_bounds_opt(&self, r: &[f32; 4], skip_printed: bool, skip_notes: bool) -> Option<[f32; 4]> {
        let x0 = r[0].max(0.0) as usize;
        let y0 = r[1].max(0.0) as usize;
        let x1 = (r[2].ceil().max(0.0) as usize).min(self.w);
        let y1 = (r[3].ceil().max(0.0) as usize).min(self.h);
        // 괄호 덧말·안내문 줄은 늘 세지 않는다 (손으로 쓴 값이 아니다)
        let printed: Vec<&[f32; 4]> = self
            .lines
            .iter()
            .zip(&self.has_digits)
            .zip(&self.notes)
            .filter(|(((_, b, p), digits), note)| {
                ((skip_printed && *p && !**digits) || (skip_notes && **note))
                    && b[0] < r[2]
                    && r[0] < b[2]
                    && b[1] < r[3]
                    && r[1] < b[3]
            })
            .map(|(((_, b, _), _), _)| b)
            .collect();
        let mut n = 0;
        let mut b = [usize::MAX, usize::MAX, 0, 0];
        for y in y0..y1 {
            for x in x0..x1 {
                if !self.all[y * self.w + x] {
                    continue;
                }
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                if printed
                    .iter()
                    .any(|l| l[0] <= fx && fx < l[2] && l[1] <= fy && fy < l[3])
                {
                    continue;
                }
                n += 1;
                b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
            }
        }
        (n >= MIN_PIXELS).then(|| {
            [
                b[0] as f32,
                b[1] as f32,
                (b[2] + 1) as f32,
                (b[3] + 1) as f32,
            ]
        })
    }

    /// 큰 빈 값 칸 `r`을 줄마다 나눈다: 칸에 걸친 OCR 줄 가운데 값일 수 있는 줄(흐리게 읽혔거나 숫자가 든 줄)마다
    /// 칸과 겹치는 부분, 그리고 어느 OCR 줄에도 들지 않은 잉크(못 읽은 손글씨)의 범위
    fn value_rows(&self, r: &[f32; 4]) -> Vec<[f32; 4]> {
        let hits: Vec<(&[f32; 4], bool)> = self
            .lines
            .iter()
            .zip(&self.has_digits)
            .filter(|((_, b, _), _)| b[0] < r[2] && r[0] < b[2] && b[1] < r[3] && r[1] < b[3])
            .map(|((_, b, p), d)| (b, !*p || *d))
            .collect();
        let mut out: Vec<[f32; 4]> = hits
            .iter()
            .filter(|(_, value)| *value)
            // 칸에 절반도 안 걸친 줄은 이 칸의 값이 아니다 (아랫줄 "(팩스 번호) 02-…"의 위쪽 절반만 가려졌다)
            .filter(|(b, _)| {
                (b[3].min(r[3]) - b[1].max(r[1])) >= ROW_IN * (b[3] - b[1])
            })
            .map(|(b, _)| [b[0].max(r[0]), b[1].max(r[1]), b[2].min(r[2]), b[3].min(r[3])])
            .collect();
        // OCR 줄 밖의 잉크
        let x0 = r[0].max(0.0) as usize;
        let y0 = r[1].max(0.0) as usize;
        let x1 = (r[2].ceil().max(0.0) as usize).min(self.w);
        let y1 = (r[3].ceil().max(0.0) as usize).min(self.h);
        let mut n = 0;
        let mut b = [usize::MAX, usize::MAX, 0, 0];
        for y in y0..y1 {
            for x in x0..x1 {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                if self.all[y * self.w + x]
                    && !hits
                        .iter()
                        .any(|(l, _)| l[0] <= fx && fx < l[2] && l[1] <= fy && fy < l[3])
                {
                    n += 1;
                    b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
                }
            }
        }
        if n >= MIN_PIXELS {
            out.push([b[0] as f32, b[1] as f32, (b[2] + 1) as f32, (b[3] + 1) as f32]);
        }
        out
    }

    /// `r`의 가운데 높이에 걸친 OCR 줄이 있고 모두 또렷한 인쇄 줄인가
    fn on_printed_lines(&self, r: &[f32; 4]) -> bool {
        let cy = (r[1] + r[3]) / 2.0;
        let mut any = false;
        for (_, b, printed) in &self.lines {
            if b[0] < r[2] && r[0] < b[2] && b[1] <= cy && cy <= b[3] {
                if !*printed {
                    return false;
                }
                any = true;
            }
        }
        any
    }

    /// 세로줄 `x`에서 `y0..y1` 사이에 적힌 픽셀이 2개 이상인가 (잡티 하나는 세지 않는다)
    pub(crate) fn col_ink(&self, x: i64, y0: usize, y1: usize) -> bool {
        if x < 0 || x as usize >= self.w {
            return false;
        }
        let x = x as usize;
        (y0..y1.min(self.h))
            .filter(|&y| self.all[y * self.w + x])
            .take(2)
            .count()
            >= 2
    }

    /// 한쪽 끝 맞추기. `edge` = 지금 끝의 x, `dir` = 사각형 안쪽 방향(왼쪽 끝이면 +1, 오른쪽 끝이면 −1),
    /// `far` = 반대쪽 끝의 x. 새 끝의 x를 돌려준다 (못 정하면 그대로)
    fn snap_edge(&self, edge: f32, far: f32, dir: i64, y0: usize, y1: usize, g: f32) -> f32 {
        let tol = (0.06 * g).round().max(1.0) as i64;
        // 한 글자로 보는 빈틈: 한글은 글자 안에도 빈틈이 있다 ("행"의 ㅎ과 ㅐ 사이 2~3px). 키와 값 사이는 이보다 넓다
        let glue = (GLYPH_GAP_G * g).round().max(1.0) as i64;
        let pad = (EDGE_PAD_G * g).max(2.0);
        let e = edge.round() as i64;
        let limit = (BLOB_G * g) as i64;
        let ink = |x: i64| self.col_ink(x, y0, y1);
        // 안쪽으로 가는 걸음 수 한도 (반대쪽 끝에서 G 절반은 남긴다)
        let room = ((far - edge).abs() - 0.5 * g).max(0.0) as i64;
        // `from`에서 `step` 방향으로 첫 잉크까지의 걸음 수
        let first_ink = |from: i64, step: i64, max: i64| (0..=max).find(|k| ink(from + step * k));
        let seed = (-tol..=tol).map(|k| e + k).find(|&x| ink(x));
        let Some(seed) = seed else {
            // 끝이 빈 곳: 안쪽 첫 잉크 앞까지 줄인다
            return first_ink(e, dir, room).map_or(edge, |k| {
                let x = (e + dir * k) as f32;
                if dir > 0 {
                    (x - pad).max(edge)
                } else {
                    (x + 1.0 + pad).min(edge)
                }
            });
        };
        // 끝을 가로지르는 글자의 범위: `tol` 이하 틈은 같은 글자로 본다
        let walk = |step: i64| -> Option<i64> {
            let mut x = seed;
            let mut gap = 0;
            let mut last = seed;
            for _ in 0..=limit {
                x += step;
                if ink(x) {
                    last = x;
                    gap = 0;
                } else {
                    gap += 1;
                    if gap > glue {
                        return Some(last);
                    }
                }
            }
            None
        };
        // 안쪽으로 한도까지 이어지면 값의 글자들이 붙어 있는 것이라 건드리지 않는다. 바깥쪽으로 한도까지 이어지는 것은
        // 남의 글자가 길게 붙어 있는 것이다 (키 글자들)
        let Some(in_end) = walk(dir) else {
            return edge;
        };
        let out_end = walk(-dir).unwrap_or(seed - dir * limit);
        let outside = ((e - out_end) * dir).max(0) as f32;
        let inside = ((in_end - e) * dir).max(0) as f32;
        // 아주 가는 덩어리는 글자가 아니라 지우고 남은 표 선이다 → 남의 글자처럼 건너뛴다
        let thin = ((in_end - out_end).abs() + 1) as f32 <= (THIN_G * g).max(2.0);
        if thin || (outside >= FOREIGN_OUT_G * g && inside <= FOREIGN_IN_G * g) {
            // 남의 글자: 그 글자 다음 잉크 앞으로 물린다
            let from = in_end + dir * (glue + 1);
            let left = room - ((from - e) * dir).max(0);
            if left < 0 {
                return edge;
            }
            return first_ink(from, dir, left).map_or(edge, |k| {
                let x = (from + dir * k) as f32;
                // 여백은 남의 글자와 값 사이 틈의 가운데를 넘지 않는다 (틈이 여백보다 좁으면 남의 글자에 닿는다)
                let mid = (in_end as f32 + x) / 2.0;
                let moved = if dir > 0 {
                    (x - pad).max(mid)
                } else {
                    (x + 1.0 + pad).min(mid + 1.0)
                };
                if (moved - edge).abs() > SKIP_IN_G * g {
                    edge
                } else {
                    moved
                }
            });
        }
        if outside <= EXTEND_G * g {
            // 값의 글자: 글자 끝까지 넓힌다
            let x = out_end as f32;
            return if dir > 0 { x - pad } else { x + 1.0 + pad };
        }
        edge
    }

    /// 사각형 하나의 좌우 끝을 글자 사이 빈틈에 맞춘다. `left`/`right`가 false면 그쪽 끝은 건드리지 않는다
    /// (같은 행의 다른 사각형이 그 끝에 닿아 있을 때 — 끝을 물리면 둘 사이에 구멍이 난다)
    fn snap(&self, r: [f32; 4], g: f32, left: bool, right: bool) -> [f32; 4] {
        let h = height(&r);
        if width(&r) < 1.5 * g || h < 4.0 {
            return r;
        }
        // 가운데 70% 높이만 본다 (위아래 끝은 표의 가로선·이웃 줄 획이 걸린다)
        let y0 = (r[1] + 0.15 * h).max(0.0) as usize;
        let y1 = (r[3] - 0.15 * h).ceil().max(0.0) as usize;
        let mut out = r;
        if left {
            out[0] = self.snap_edge(r[0], r[2], 1, y0, y1, g);
        }
        if right {
            out[2] = self.snap_edge(r[2] - 1.0, r[0], -1, y0, y1, g);
        }
        if out[2] - out[0] < 0.5 * g {
            return r;
        }
        out
    }

    /// 같은 행에서 겹치거나 맞닿은 사각형을 하나로. 높이가 크게 다르면 합치지 않고, 작은 쪽이 큰 쪽 안에 들어 있으면 버린다
    fn merge(items: &mut Vec<Item>, g: f32) {
        loop {
            let mut hit = None;
            'find: for i in 0..items.len() {
                for j in i + 1..items.len() {
                    let (a, b) = (&items[i], &items[j]);
                    if (a.kind == TidyKind::Sign) != (b.kind == TidyKind::Sign) {
                        continue;
                    }
                    let (small, big) = if area(&a.r) <= area(&b.r) {
                        (i, j)
                    } else {
                        (j, i)
                    };
                    // 높이가 비슷하고 위아래가 맞는 사각형은 합친다 (둘 다 덮던 자리가 그대로 남는다)
                    let (ha, hb) = (height(&a.r), height(&b.r));
                    let align = MERGE_ALIGN * ha.min(hb);
                    if x_gap(&a.r, &b.r) <= TOUCH_G * g
                        && (a.r[1] - b.r[1]).abs() <= align
                        && (a.r[3] - b.r[3]).abs() <= align
                        && v_overlap(&a.r, &b.r) >= MERGE_OVERLAP
                        && ha.max(hb) <= MERGE_H_RATIO * ha.min(hb)
                    {
                        hit = Some((i, j, Join::Union));
                        break 'find;
                    }
                    // 작은 쪽이 큰 쪽 안에 들어 있을 때: 거의 다 들어 있으면 버리고, 옆으로만 조금 나와 있으면 큰 쪽을
                    // 그만큼 넓힌다. 위아래로 나와 있으면 둘 다 둔다 — 버리면 나온 부분이 드러난다
                    // (dev_s41 s41_0011 여권번호: 빈 값 칸 안에 70% 든 탐지를 버려 오른쪽 38px가 드러남)
                    let inside = inter(&a.r, &b.r) / area(&items[small].r).max(1.0);
                    if inside >= INSIDE_ALL {
                        hit = Some((big, small, Join::Drop));
                        break 'find;
                    }
                    let (s, l) = (&items[small].r, &items[big].r);
                    let tol = INSIDE_Y_TOL * height(l);
                    if inside >= INSIDE && s[1] >= l[1] - tol && s[3] <= l[3] + tol {
                        hit = Some((big, small, Join::WidenX));
                        break 'find;
                    }
                }
            }
            let Some((keep, gone, join)) = hit else {
                return;
            };
            let b = items[gone];
            let a = &mut items[keep];
            match join {
                Join::Union => {
                    a.r = [
                        a.r[0].min(b.r[0]),
                        a.r[1].min(b.r[1]),
                        a.r[2].max(b.r[2]),
                        a.r[3].max(b.r[3]),
                    ];
                }
                Join::WidenX => {
                    a.r[0] = a.r[0].min(b.r[0]);
                    a.r[2] = a.r[2].max(b.r[2]);
                }
                Join::Drop => {}
            }
            if b.kind.rank() < a.kind.rank() {
                a.kind = b.kind;
                a.idx = b.idx;
            }
            items.remove(gone);
        }
    }

    /// 마스크 사각형 정리. `rects[i]`의 종류가 `kinds[i]`. 결과 = (출처로 남길 원래 사각형 번호, 사각형)
    pub fn tidy(&self, rects: &[[f32; 4]], kinds: &[TidyKind]) -> Vec<(usize, [f32; 4])> {
        self.tidy_at(rects, kinds, &[])
    }

    /// [`Marks::tidy`]와 같되, `joints`(값이 탐지되지 않은 글자 바로 뒤에서 시작하는 자리)에서는 사각형 왼쪽 끝을
    /// 두 글자 사이의 틈에 둔다 (팩 `[mask] joints`, crates/detect-seal/src/joint.rs)
    pub fn tidy_at(
        &self,
        rects: &[[f32; 4]],
        kinds: &[TidyKind],
        joints: &[Joint],
    ) -> Vec<(usize, [f32; 4])> {
        let g = self.glyph_h().unwrap_or(0.6 * self.std_h).max(6.0);
        let dets: Vec<[f32; 4]> = rects
            .iter()
            .zip(kinds)
            .filter(|(_, k)| **k == TidyKind::Det)
            .map(|(r, _)| *r)
            .collect();
        // 칸 이름과 붙어 읽힌 값이 시작하는 x (틈을 찾은 자리만)
        let edges: Vec<(f32, Joint)> = joints
            .iter()
            .filter_map(|j| self.joint_edge(j, g).map(|x| (x, *j)))
            .collect();
        let mut items: Vec<Item> = Vec::new();
        for (idx, (r, &kind)) in rects.iter().zip(kinds).enumerate() {
            if kind == TidyKind::Det {
                items.push(Item { idx, kind, r: *r });
                continue;
            }
            if kind == TidyKind::Sign {
                // 또렷한 인쇄 줄에서 이름 탐지 왼쪽으로 나온 서명란은 키 글자("성 명:")를 덮는다 → 탐지의 왼쪽 끝에서 자른다
                let mut sr = *r;
                for d in dets.iter().filter(|d| {
                    v_overlap(d, r) >= ROW_OVERLAP && d[0] > r[0] && d[0] < r[2] && self.on_printed_lines(d)
                }) {
                    // 잘라 낼 부분에 인쇄 글자 말고 다른 잉크(손으로 쓴 서명)가 있으면 자르지 않는다
                    let left = [sr[0], sr[1], d[0], sr[3]];
                    if self.ink_bounds(&left, true).is_none() {
                        sr[0] = sr[0].max(d[0]);
                    }
                }
                // 칸 이름이 분명한 자리가 서명란 안에 있으면 그 오른쪽만 본다: "성명 최정아" 칸을 서명란으로 잡으면
                // 칸 이름 폭 때문에 이름 탐지가 덮은 비율이 낮게 나와 서명으로 남았다
                let at = edges
                    .iter()
                    .filter(|(x, j)| {
                        let cy = (j.y0 + j.y1) / 2.0;
                        j.key_x.is_some()
                            && cy >= sr[1]
                            && cy <= sr[3]
                            && sr[0] < *x
                            && *x < sr[2]
                            && *x - sr[0] <= SIGN_REACH_G * g
                    })
                    .map(|(x, _)| *x)
                    .fold(None, |m: Option<f32>, x| Some(m.map_or(x, |v| v.max(x))));
                let from = at.unwrap_or(sr[0]);
                // 서명란을 이름 탐지 하나가 거의 다 덮고 있으면 그 "서명"은 읽힌 이름이다
                let covered = dets
                    .iter()
                    .filter(|d| v_overlap(d, &sr) >= ROW_OVERLAP)
                    .map(|d| (d[2].min(sr[2]) - d[0].max(from)).max(0.0))
                    .fold(0.0, f32::max);
                if at.is_some() && covered >= SIGN_COVERED * (sr[2] - from) {
                    sr[0] = from;
                }
                let r = &sr;
                // 그 서명란은 이름 사각형과 합쳐지게 줄 메움처럼 다룬다 (버리면 이름 사각형 밖으로 나온 부분이 드러난다 —
                // dev2_s45 s45_0024 서명 줄 이름의 왼쪽 14px)
                let kind = if covered < SIGN_COVERED * width(r) {
                    kind
                } else {
                    TidyKind::Fill
                };
                // 칸 이름 옆의 읽힌 이름: 탐지가 오른쪽 끝까지 덮고 있으면 이 사각형이 더 가릴 것이 없다
                // (남기면 이름 줄 위아래의 표 선까지 덮는 큰 사각형이 된다)
                if at.is_some()
                    && kind == TidyKind::Fill
                    && dets
                        .iter()
                        .any(|d| v_overlap(d, r) >= ROW_OVERLAP && d[0] <= r[0] + TOUCH_G * g && d[2] >= r[2] - TOUCH_G * g)
                {
                    continue;
                }
                items.push(Item { idx, kind, r: *r });
                continue;
            }
            // 1. 탐지와 겹치는 부분 잘라 내기
            let mut pieces = vec![*r];
            let mut cut = false;
            for d in dets.iter().filter(|d| v_overlap(d, r) >= ROW_OVERLAP) {
                let mut next = Vec::new();
                for p in pieces {
                    if d[2] <= p[0] || p[2] <= d[0] || d[3] <= p[1] || p[3] <= d[1] {
                        next.push(p);
                        continue;
                    }
                    // 여러 행에 걸친 큰 칸: 탐지가 있는 행만 잘라 내고 위아래 행은 남긴다
                    let (mut top, mut bot) = (p[1], p[3]);
                    let tall = height(&p) > TALL_RATIO * height(d);
                    // 탐지가 조각의 높이를 다 덮지 못하면 자르지 않는다: 손글씨·기울어진 줄에서는 글자가 탐지 사각형
                    // 위아래로 나와 있고, 그 부분은 이 짐작 사각형만 덮고 있다 (dev2_s45 s45_0038 급여 금액 덮임 25%)
                    let tol = CUT_TOL * height(d);
                    if !tall && (p[1] < d[1] - tol || p[3] > d[3] + tol) {
                        next.push(p);
                        continue;
                    }
                    cut = true;
                    if tall {
                        if d[1] - p[1] >= 0.5 * height(d) {
                            next.push([p[0], p[1], p[2], d[1]]);
                            top = d[1];
                        }
                        if p[3] - d[3] >= 0.5 * height(d) {
                            next.push([p[0], d[3], p[2], p[3]]);
                            bot = d[3];
                        }
                    }
                    if d[0] > p[0] && !kind.from_key() {
                        next.push([p[0], top, d[0], bot]);
                    }
                    if d[2] < p[2] {
                        next.push([d[2], top, p[2], bot]);
                    }
                }
                pieces = next;
            }
            // 2. 가는 조각·빈 사각형 버리기. 잘린 조각과 빈 값 칸은 그 안에 적힌 범위로 줄인다
            //    (빈 값 칸은 OCR이 못 읽은 값을 위한 것이라 인쇄 OCR 줄 안의 잉크는 세지 않는다 — 머리글만 든 칸은 버려진다)
            let pad = TIGHT_PAD_G * g;
            // 여러 줄에 걸친 빈 값 칸은 줄마다 나눈다 (사업자등록신청서 "연락처" 옆 전화 세 줄이 한 덩어리로 가려졌다)
            let pieces: Vec<[f32; 4]> = pieces
                .into_iter()
                .flat_map(|p| {
                    if kind == TidyKind::Empty && (cut || height(&p) > ROWS_MIN_H * self.std_h) {
                        self.value_rows(&p)
                    } else {
                        vec![p]
                    }
                })
                .collect();
            for p in pieces {
                let p = if cut || kind == TidyKind::Empty {
                    let Some(b) = self.ink_bounds(&p, kind == TidyKind::Empty) else {
                        continue;
                    };
                    [
                        (b[0] - pad).max(p[0]),
                        (b[1] - pad).max(p[1]),
                        (b[2] + pad).min(p[2]),
                        (b[3] + pad).min(p[3]),
                    ]
                } else {
                    p
                };
                let (w, h) = (width(&p), height(&p));
                // 키에서 잡는 칸의 값은 글자 둘 이상이다 (폭이 글자 하나면 키의 끝 글자·줄표·표 선 조각)
                let min_w = if kind.from_key() { KEY_CELL_W_G } else { SLIVER_W_G };
                if w < min_w * g || h < SLIVER_H_G * g || (w < 1.2 * g && h > STRIP_RATIO * w) {
                    continue;
                }
                // 적힌 것이 없거나 괄호 덧말·안내문만 들어 있으면 버린다 ("계좌번호" 아래 "(또는 증권번호)")
                let Some(ink) = self.ink_bounds_opt(&p, false, true) else {
                    continue;
                };
                // 적힌 범위가 글자 하나 반도 안 되면 문장 부호·줄표다
                if area(&ink) < TINY_AREA_G2 * g * g {
                    continue;
                }
                items.push(Item { idx, kind, r: p });
            }
        }
        // 3. 합치기
        Self::merge(&mut items, g);
        // 3-1. 칸 이름과 붙어 읽힌 값: 왼쪽 끝을 두 글자 사이의 틈에 두고, 앞 글자 위에만 놓인 짐작 사각형은 버린다
        items.retain(|it| {
            matches!(it.kind, TidyKind::Det | TidyKind::Sign) || !Self::on_prev_char(&it.r, &edges, g)
        });
        let clipped: Vec<bool> = items
            .iter_mut()
            .map(|it| {
                if it.kind != TidyKind::Sign {
                    return Self::clip_left(&mut it.r, &edges, g, REACH_G * g).is_some();
                }
                // 서명란: 잘라 낼 부분에서 값의 줄 띄 위아래에 적힌 것(손으로 쓴 서명)이 없을 때만 자른다.
                // 줄 띄 안의 잉크는 OCR이 값 앞의 글자로 읽은 칸 이름이다
                let mut r = it.r;
                if let Some(j) = Self::clip_left(&mut r, &edges, g, SIGN_REACH_G * g) {
                    // 위아래 띠는 탐지가 있는 다른 OCR 줄에서 멈춘다: 그 줄의 잉크는 읽힌 값이지 서명이 아니다
                    // (이름 칸 아래의 "주소 서울 서초구…" 줄이 손글씨라 서명으로 세어졌다)
                    let (mut top, mut bot) = (it.r[1], it.r[3]);
                    for (_, b, _) in &self.lines {
                        let has_det = dets
                            .iter()
                            .any(|d| v_overlap(d, b) >= ROW_OVERLAP && d[0] < b[2] && b[0] < d[2]);
                        if !has_det || b[2] <= it.r[0] || r[0] <= b[0] {
                            continue;
                        }
                        let cy = (b[1] + b[3]) / 2.0;
                        if cy > j.y1 {
                            bot = bot.min(b[1]);
                        } else if cy < j.y0 {
                            top = top.max(b[3]);
                        }
                    }
                    let above = [it.r[0], top, r[0], j.y0.min(it.r[3])];
                    let below = [it.r[0], j.y1.max(it.r[1]), r[0], bot];
                    // 폭이 아주 좁은 잉크는 표의 세로선이다. 글자 높이의 0.6배보다 낮은 띠에는 서명이 들어가지 않는다
                    let written = |q: &[f32; 4]| {
                        height(q) >= SLIVER_H_G * g
                            && self.ink_bounds(q, true).is_some_and(|b| width(&b) > (THIN_G * g).max(2.0))
                    };
                    if !written(&above) && !written(&below) {
                        it.r = r;
                    }
                }
                false
            })
            .collect();
        // 4. 끝 맞추기 (서명란은 그대로 — 획 꼬리를 따라 잡은 범위다)
        let before: Vec<[f32; 4]> = items.iter().map(|it| it.r).collect();
        for (i, it) in items.iter_mut().enumerate() {
            if it.kind == TidyKind::Sign {
                continue;
            }
            let free = |x: f32| {
                !before.iter().enumerate().any(|(j, o)| {
                    j != i
                        && v_overlap(o, &before[i]) >= 0.3
                        && o[0] - TOUCH_G * g <= x
                        && x <= o[2] + TOUCH_G * g
                })
            };
            // 흐리게 읽힌 줄(손글씨·흐린 스캔)에 걸친 사각형은 끝을 건드리지 않는다: 글자 위치가 부정확하고 획이
            // 끊겨 있어 값의 글자를 남의 글자로 볼 수 있다 (개발용 세트에서 일부만 가려진 값 9건)
            if !self.on_printed_lines(&before[i]) {
                continue;
            }
            it.r = self.snap(it.r, g, !clipped[i] && free(before[i][0]), free(before[i][2]));
            // 위아래도 적힌 범위에 맞춘다 (줄 박스 높이 그대로면 표의 가로선까지 닿는다). 넓히지는 않는다
            if let Some(b) = self.ink_bounds(&it.r, false) {
                let pad = V_PAD_G * g;
                it.r[1] = it.r[1].max(b[1] - pad);
                it.r[3] = it.r[3].min(b[3] + pad);
            }
        }
        // 5. 다시 합치기
        Self::merge(&mut items, g);
        items.into_iter().map(|it| (it.idx, it.r)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use ocr::{OcrLine, OcrPage};
    use rulepack::InkDef;

    fn ink_opts() -> InkDef {
        InkDef {
            dark_max: 140,
            printed_min_conf: 0.9,
            printed_max_h: 1.5,
            rule_len_h: 3.0,
            min_size_h: 0.4,
            max_size_h: 3.0,
            join_gap_h: 0.8,
            row_pad_h: 0.3,
            value_width_h: 15.0,
            below_h: 1.5,
            pad_h: 0.2,
            undetected_all_ink: false,
            unknown_key_max_conf: 0.0,
            unknown_key_gap_h: 0.0,
        }
    }

    fn line(text: &str, r: [f32; 4]) -> OcrLine {
        let n = text.chars().count().max(1) as f32;
        let w = (r[2] - r[0]) / n;
        OcrLine {
            text: text.to_string(),
            confidence: 0.99,
            poly: [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]],
            char_boxes: (0..text.chars().count())
                .map(|i| [r[0] + w * i as f32, r[1], r[0] + w * (i + 1) as f32, r[3]])
                .collect(),
        }
    }

    /// 글자 하나 = 폭 16 · 높이 20인 검은 덩어리 (글자 사이 틈 4)
    fn glyphs(img: &mut RgbImage, x: u32, y: u32, n: u32) {
        for k in 0..n {
            for yy in y..y + 20 {
                for xx in x + k * 20..x + k * 20 + 16 {
                    img.put_pixel(xx, yy, Rgb([0, 0, 0]));
                }
            }
        }
    }

    fn page() -> (RgbImage, OcrPage) {
        let mut img = RgbImage::from_pixel(600, 200, Rgb([255, 255, 255]));
        // 키 "성명"(x 40~76) 바로 뒤에 값 세 글자(x 80~136)
        glyphs(&mut img, 40, 50, 5);
        // 다른 인쇄 줄 (글자 높이 G를 재는 데 쓰인다)
        glyphs(&mut img, 40, 120, 6);
        let page = OcrPage {
            width: 600,
            height: 200,
            replaced: Vec::new(),
            lines: vec![
                line("성명홍길동", [40.0, 46.0, 136.0, 74.0]),
                line("머리글머리글", [40.0, 116.0, 156.0, 144.0]),
            ],
        };
        (img, page)
    }

    #[test]
    fn overlapping_pieces_become_one_box_and_edges_stop_at_glyph_gaps() {
        let (img, page) = page();
        let marks = Marks::new(&img, &page, &ink_opts(), 40).unwrap();
        // 탐지 조각 둘(겹침) + 줄 메움: 왼쪽 끝 x=72는 키 "명"(x 60~76)을 가로지른다
        let rects = [
            [72.0, 46.0, 112.0, 74.0],
            [104.0, 46.0, 146.0, 74.0],
            [72.0, 47.0, 146.0, 73.0],
        ];
        let kinds = [TidyKind::Det, TidyKind::Det, TidyKind::Fill];
        let out = marks.tidy(&rects, &kinds);
        assert_eq!(out.len(), 1, "{out:?}");
        let r = out[0].1;
        // 왼쪽 끝은 "명"(~76)과 값 첫 글자(80~) 사이, 오른쪽 끝은 마지막 글자(~136) 바로 뒤
        assert!(r[0] > 76.0 && r[0] <= 80.0, "{r:?}");
        assert!(r[2] >= 136.0 && r[2] <= 142.0, "{r:?}");
    }

    #[test]
    fn guess_boxes_over_nothing_or_left_of_a_detection_are_dropped() {
        let (img, page) = page();
        let marks = Marks::new(&img, &page, &ink_opts(), 40).unwrap();
        let rects = [
            // 이름 탐지
            [78.0, 46.0, 138.0, 74.0],
            // 서명 줄 이름: 키까지 덮음 → 탐지 왼쪽 조각은 버림
            [36.0, 46.0, 130.0, 74.0],
            // 빈 곳의 빈 값 칸
            [300.0, 46.0, 400.0, 74.0],
            // 표 선 자리의 세로 띠
            [500.0, 20.0, 512.0, 110.0],
            // 인쇄 머리글만 든 빈 값 칸
            [40.0, 116.0, 156.0, 144.0],
        ];
        let kinds = [
            TidyKind::Det,
            TidyKind::SignName,
            TidyKind::Empty,
            TidyKind::Ink,
            TidyKind::Empty,
        ];
        let out = marks.tidy(&rects, &kinds);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].0, 0);
        assert!(out[0].1[0] > 76.0, "{:?}", out[0].1);
    }
}
