//! 칸 이름을 찾고, 그 옆에서 값을 적을 빈 자리를 찾는다.

use image::RgbImage;
use ocr::OcrPage;

use super::fields::Kind;

/// 이보다 어두우면 잉크(글자·선)로 본다. 서식의 옅은 회색 바탕(이름 칸)은 잉크가 아니다
const INK_LUMA: u32 = 185;
/// 글자 사이가 글자 높이의 이 배수보다 벌어지면 다른 덩어리로 본다
const GAP: f32 = 0.8;
/// 칸 이름 뒤 괄호 안 글자 수 상한 — "성명(한자)"처럼 짧은 덧말만 이름의 일부로 본다
const MAX_PAREN: usize = 24;
/// 이보다 밝으면 옅은 선도 아니다
const FAINT_LUMA: u32 = 238;
/// 옅은 선은 양옆(4픽셀 떨어진 곳)보다 이만큼은 어둡다. 넓게 칠한 회색 바탕은 양옆과 밝기가 같다
const FAINT_STEP: u32 = 12;
/// 가로 줄에서 잉크가 이 비율을 넘으면 가로선으로 본다 (점선은 절반쯤만 잉크다)
const LINE_INK: f32 = 0.3;
/// 칸 이름 앞에 붙어도 되는 글자 (번호·기호)
const PREFIX: &str = "(（①②③④⑤⑥⑦⑧⑨⑩⑪⑫⑬⑭⑮⑯⑰⑱⑲⑳*※·ㆍ-.)]0123456789";

/// 찾은 칸 이름
#[derive(Debug, Clone)]
pub struct LabelHit {
    pub kind: Kind,
    /// 이름(덧말 포함)의 사각형 [x0, y0, x1, y1]
    pub rect: [f32; 4],
    /// 글자 한 줄의 높이 (여러 줄로 나뉜 이름은 `rect`가 더 높다)
    line_h: f32,
}

impl LabelHit {
    pub fn new(kind: Kind, rect: [f32; 4]) -> Self {
        LabelHit {
            kind,
            rect,
            line_h: rect[3] - rect[1],
        }
    }

    /// 글자 한 줄의 높이
    pub fn height(&self) -> f32 {
        self.line_h
    }

    /// 여러 줄로 나뉜 이름인가 (좁은 표 머리글)
    pub fn stacked(&self) -> bool {
        self.rect[3] - self.rect[1] > 1.5 * self.line_h
    }

    pub fn center_y(&self) -> f32 {
        (self.rect[1] + self.rect[3]) / 2.0
    }
}

fn union(boxes: &[[f32; 4]]) -> [f32; 4] {
    boxes
        .iter()
        .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })
}

/// 쪽의 글자에서 칸 이름을 찾는다.
///
/// 칸 이름은 혼자 떨어져 있어야 한다: 앞은 줄 시작·빈칸·번호 기호, 뒤는 줄 끝·빈칸·쌍점·짧은 괄호 덧말.
/// "성명을 적습니다" 같은 안내문 속 낱말은 뒤 글자가 붙어 있어서 걸러진다.
pub fn find_labels(page: &OcrPage, keys: &[(Vec<char>, Kind)]) -> Vec<LabelHit> {
    let mut out = Vec::new();
    // 빈칸으로 떨어진 글자 덩어리 (여러 줄로 나뉜 이름을 찾을 때 쓴다)
    let mut segs: Vec<Seg> = Vec::new();
    for line in &page.lines {
        // 공백을 뺀 글자와 그 박스
        let cs: Vec<(char, [f32; 4])> = line
            .text
            .chars()
            .zip(line.char_boxes.iter().copied())
            .filter(|(c, _)| !c.is_whitespace())
            .collect();
        if cs.is_empty() {
            continue;
        }
        let h = (line.poly[2][1] - line.poly[0][1]).max(4.0);
        let apart = |i: usize| cs[i].1[0] - cs[i - 1].1[2] > GAP * h;
        let mut from = 0;
        for i in 1..=cs.len() {
            if i == cs.len() || apart(i) {
                let boxes: Vec<[f32; 4]> = cs[from..i].iter().map(|c| c.1).collect();
                segs.push(Seg {
                    text: cs[from..i].iter().map(|c| c.0).collect(),
                    rect: union(&boxes),
                });
                from = i;
            }
        }
        let mut i = 0;
        while i < cs.len() {
            let free_before = i == 0 || apart(i) || PREFIX.contains(cs[i - 1].0);
            let hit = free_before
                .then(|| {
                    keys.iter().find_map(|(key, kind)| {
                        let end = i + key.len();
                        // 이름의 글자는 한 줄에 있어야 한다 ("환자 | 성 명"처럼 옆 칸의 글자와 이어 읽지 않는다)
                        let level = |c: &(char, [f32; 4])| (c.1[1] - cs[i].1[1]).abs() < 0.5 * h;
                        (end <= cs.len()
                            && cs[i..end].iter().map(|c| c.0).eq(key.iter().copied())
                            && cs[i..end].iter().all(level))
                        .then_some((end, *kind))
                    })
                })
                .flatten();
            let Some((mut end, kind)) = hit else {
                i += 1;
                continue;
            };
            // 뒤에 바로 붙은 괄호 덧말·쌍점은 이름의 일부
            if end < cs.len() && !apart(end) && matches!(cs[end].0, '(' | '（') {
                let close = cs[end..]
                    .iter()
                    .take(MAX_PAREN + 2)
                    .position(|c| matches!(c.0, ')' | '）'));
                if let Some(n) = close {
                    end += n + 1;
                }
            }
            // "(휴대전화번호)"처럼 괄호로 싼 이름
            let opened = i > 0 && matches!(cs[i - 1].0, '(' | '（');
            if opened && end < cs.len() && !apart(end) && matches!(cs[end].0, ')' | '）') {
                end += 1;
            }
            if end < cs.len() && !apart(end) && matches!(cs[end].0, ':' | '：') {
                end += 1;
            }
            if end < cs.len() && !apart(end) {
                // 뒤 글자가 붙어 있다 — 문장 속 낱말
                i += 1;
                continue;
            }
            let boxes: Vec<[f32; 4]> = cs[i..end].iter().map(|c| c.1).collect();
            out.push(LabelHit::new(kind, union(&boxes)));
            i = end;
        }
    }
    out.extend(stacked_labels(&segs, keys));
    out.extend(spread_labels(&segs, keys));
    // 같은 이름을 두 번 찾았거나, 넓게 벌려 쓴 이름의 한 글자를 따로 찾은 것은 뺀다
    let covers = |a: &[f32; 4], b: &[f32; 4]| a[0] <= b[0] && a[1] <= b[1] && a[2] >= b[2] && a[3] >= b[3];
    let keep: Vec<bool> = (0..out.len())
        .map(|i| {
            !(0..out.len()).any(|j| {
                j != i && covers(&out[j].rect, &out[i].rect) && (out[j].rect != out[i].rect || j < i)
            })
        })
        .collect();
    let mut keep = keep.into_iter();
    out.retain(|_| keep.next().unwrap_or(true));
    out.sort_by(|a, b| {
        (a.rect[1], a.rect[0])
            .partial_cmp(&(b.rect[1], b.rect[0]))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// 빈칸으로 떨어진 글자 덩어리
struct Seg {
    text: Vec<char>,
    rect: [f32; 4],
}

/// 좁은 칸에서 두세 줄로 나뉜 칸 이름 ("가족" / "수당", "휴일근" / "로수당").
///
/// 위아래로 붙고 가로 가운데가 맞는 덩어리를 이어 붙인 글이 칸 이름과 똑같을 때만 맞는 것으로 본다.
fn stacked_labels(segs: &[Seg], keys: &[(Vec<char>, Kind)]) -> Vec<LabelHit> {
    let cx = |r: &[f32; 4]| (r[0] + r[2]) / 2.0;
    let mut out = Vec::new();
    for first in segs {
        let h = first.rect[3] - first.rect[1];
        let mut text = first.text.clone();
        let mut rect = first.rect;
        let mut last = first.rect;
        for _ in 0..2 {
            // 바로 아래 줄: 가로 가운데가 맞고, 세로로 한 줄 높이 안에서 이어지는 덩어리
            let next = segs
                .iter()
                .filter(|s| {
                    (cx(&s.rect) - cx(&last)).abs() < h
                        && s.rect[1] > last[1] + 0.5 * h
                        && s.rect[1] < last[3] + h
                })
                .min_by(|a, b| a.rect[1].total_cmp(&b.rect[1]));
            let Some(n) = next else { break };
            text.extend(&n.text);
            rect = union(&[rect, n.rect]);
            last = n.rect;
            if let Some((_, kind)) = keys.iter().find(|(k, _)| *k == text) {
                out.push(LabelHit {
                    kind: *kind,
                    rect,
                    line_h: h,
                });
                break;
            }
        }
    }
    out
}

/// 밝기 (0~255). 그림 밖은 흰색으로 본다
fn luma(img: &RgbImage, x: i32, y: i32) -> u32 {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return 255;
    }
    let p = img.get_pixel(x as u32, y as u32).0;
    (299 * p[0] as u32 + 587 * p[1] as u32 + 114 * p[2] as u32) / 1000
}

/// 한 줄에 넓게 벌려 쓴 칸 이름 ("성        명"). PDF에 글자마다 다른 줄로 들어 있는 경우다.
///
/// 같은 높이에서 오른쪽으로 이어지는 덩어리를 붙인 글이 칸 이름과 똑같을 때만 맞는 것으로 본다.
fn spread_labels(segs: &[Seg], keys: &[(Vec<char>, Kind)]) -> Vec<LabelHit> {
    let cy = |r: &[f32; 4]| (r[1] + r[3]) / 2.0;
    let mut out = Vec::new();
    for first in segs {
        let h = first.rect[3] - first.rect[1];
        let mut text = first.text.clone();
        let mut rect = first.rect;
        let mut last = first.rect;
        for _ in 0..4 {
            let next = segs
                .iter()
                .filter(|s| {
                    (cy(&s.rect) - cy(&last)).abs() < 0.4 * h
                        && s.rect[0] >= last[2]
                        && s.rect[0] - last[2] < 8.0 * h
                })
                .min_by(|a, b| a.rect[0].total_cmp(&b.rect[0]));
            let Some(n) = next else { break };
            text.extend(&n.text);
            rect = union(&[rect, n.rect]);
            last = n.rect;
            if let Some((_, kind)) = keys.iter().find(|(k, _)| *k == text) {
                out.push(LabelHit {
                    kind: *kind,
                    rect,
                    line_h: h,
                });
                break;
            }
        }
    }
    out
}

/// 잉크(글자·선)인가. 옅은 회색으로 그은 가는 선도 잉크다
pub fn is_ink(img: &RgbImage, x: i32, y: i32) -> bool {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return true;
    }
    let l = luma(img, x, y);
    if l < INK_LUMA {
        return true;
    }
    if l >= FAINT_LUMA {
        return false;
    }
    let lighter = |dx: i32, dy: i32| luma(img, x + dx, y + dy) >= l + FAINT_STEP;
    (lighter(-4, 0) && lighter(4, 0)) || (lighter(0, -4) && lighter(0, 4))
}

/// 세로 줄 하나에서 잉크인 픽셀의 비율
fn col_ink(img: &RgbImage, x: i32, y0: i32, y1: i32) -> f32 {
    let n = (y1 - y0).max(1);
    (y0..y1).filter(|&y| is_ink(img, x, y)).count() as f32 / n as f32
}

/// 사각형 안에 잉크가 없는가
pub fn blank(img: &RgbImage, r: [i32; 4]) -> bool {
    (r[1]..r[3]).all(|y| (r[0]..r[2]).all(|x| !is_ink(img, x, y)))
}

/// 칸 이름 오른쪽의 빈 구간 (x 시작, x 끝).
///
/// 이름 칸에 남은 자리가 좁으면 세로 칸막이 선 하나를 넘어 옆 칸까지 본다. 다른 글자를 만나면 멈춘다.
pub fn free_right(img: &RgbImage, hit: &LabelHit) -> (i32, i32) {
    let h = hit.height();
    let cy = hit.center_y();
    let (y0, y1) = ((cy - 0.35 * h) as i32, (cy + 0.35 * h) as i32);
    // 칸막이 선은 이름의 높이 전체에 걸쳐 이어진다 (글자 획은 글자 박스 높이를 다 채우지 못한다).
    // 이름이 칸 아래쪽에 붙은 서식이 있어서 박스 밖으로는 넓히지 않는다
    let (ly0, ly1) = (hit.rect[1] as i32, hit.rect[3] as i32);
    let limit = img.width() as i32 - (0.5 * h) as i32;
    let mut start = (hit.rect[2] + 0.3 * h) as i32;
    let mut x = start;
    let mut crossed = false;
    while x < limit {
        if col_ink(img, x, y0, y1) == 0.0 {
            x += 1;
            continue;
        }
        let narrow = ((x - start) as f32) < 3.0 * h;
        if !crossed && narrow && col_ink(img, x, ly0, ly1) >= 0.95 {
            let mut e = x;
            while e < limit && e - x < 8 && col_ink(img, e, ly0, ly1) >= 0.95 {
                e += 1;
            }
            crossed = true;
            start = e + (0.3 * h) as i32;
            x = start;
            continue;
        }
        break;
    }
    (start, x)
}

/// 가로 줄 하나에서 잉크인 픽셀의 비율
fn row_ink(img: &RgbImage, y: i32, x0: i32, x1: i32) -> f32 {
    let n = (x1 - x0).max(1);
    (x0..x1).filter(|&x| is_ink(img, x, y)).count() as f32 / n as f32
}

/// 칸 이름 바로 아래 칸의 안쪽 사각형 [x0, y0, x1, y1].
///
/// 표 머리글 칸에 이름이 있고 값은 그 아래 칸에 적는 서식용이다 (임금 대장의 "성명" 등).
/// 이름 밑으로 내려가다 만나는 가로선 하나를 넘고, 그 아래에서 선으로 둘러싸인 빈 칸을 찾는다.
/// 아래 칸이 이름을 가로로 다 품지 못하면 다른 열의 칸이므로 쓰지 않는다.
pub fn cell_below(img: &RgbImage, hit: &LabelHit) -> Option<[i32; 4]> {
    cell_below_from(img, hit, hit.rect[3] as i32)
}

/// [`cell_below`]와 같되 `y_from` 아래에서 찾는다 (이름이 여러 줄이어서 이름 칸의 끝이 더 아래인 경우)
pub fn cell_below_from(img: &RgbImage, hit: &LabelHit, y_from: i32) -> Option<[i32; 4]> {
    let (x0, x1) = (hit.rect[0] as i32, hit.rect[2] as i32);
    cell_under(img, x0, x1, y_from, hit.height())
}

/// 표에서 `cell` 바로 아래 줄의 칸 (같은 열). `hit` = 그 열의 머리글
pub fn next_cell(img: &RgbImage, hit: &LabelHit, cell: [i32; 4]) -> Option<[i32; 4]> {
    let (x0, x1) = (hit.rect[0] as i32, hit.rect[2] as i32);
    cell_under(img, x0, x1, cell[3], hit.height())
}

/// `y_from` 아래에서 가로선 하나를 넘어 찾은 칸. `lx0..lx1` = 칸이 품어야 하는 가로 범위, `h` = 글자 높이
fn cell_under(img: &RgbImage, lx0: i32, lx1: i32, y_from: i32, h: f32) -> Option<[i32; 4]> {
    let cx = (lx0 + lx1) / 2;
    let max_y = (img.height() as i32).min(y_from + (4.0 * h) as i32);
    // 가로선: 이름 폭 전체에 걸쳐 이어진 줄
    // 점선도 가로선이다 (처방전의 약 이름 줄). 글자의 가로획과 달리 선은 몇 픽셀 안에서 끝난다
    let line = (y_from + 1..max_y).find(|&y| row_ink(img, y, lx0, lx1) > 0.0)?;
    if row_ink(img, line, lx0, lx1) < LINE_INK {
        return None;
    }
    let top = (line..line + 8).find(|&y| row_ink(img, y, lx0, lx1) == 0.0)? + 1;
    // 칸의 아래 끝: 이름 폭 안에서 처음 만나는 잉크 (칸 높이는 글자 높이의 4배까지만 쓴다)
    let cap = (img.height() as i32).min(top + (4.0 * h) as i32);
    let bottom = (top..cap)
        .find(|&y| row_ink(img, y, lx0, lx1) > 0.0)
        .unwrap_or(cap)
        - 1;
    // 아래를 막은 것이 선이어야 한다 — 글자면 칸이 아니라 다른 이름 위의 빈틈이다
    if bottom + 1 < cap && row_ink(img, bottom + 1, lx0, lx1) < LINE_INK {
        return None;
    }
    if ((bottom - top) as f32) < 0.9 * h {
        return None;
    }
    // 칸의 좌우 끝: 칸 높이의 가운데 띠에 잉크가 나올 때까지.
    // 멈춘 곳이 칸막이 선이어야 한다 — 글자에서 멈췄으면 칸이 아니라 한 줄 안의 빈틈이다
    let (by0, by1) = (top + 1, bottom - 1);
    let clear = |x: i32| col_ink(img, x, by0, by1) == 0.0;
    let wall = |x: i32| col_ink(img, x, by0, by1) >= 0.95;
    // 옆에 세로선이 없는 표(왼쪽·오른쪽 끝이 트인 표)는 이름 폭에 글자 높이만큼 더한 곳까지 쓴다
    let left = match (0..cx).rev().find(|&x| !clear(x)) {
        Some(x) if wall(x) => x + 2,
        Some(_) => return None,
        None => (lx0 - h as i32).max(0),
    };
    let right = match (cx..img.width() as i32).find(|&x| !clear(x)) {
        Some(x) if wall(x) => x - 2,
        Some(_) => return None,
        None => (lx1 + h as i32).min(img.width() as i32),
    };
    (left <= lx0 && right >= lx1).then_some([left, top, right, bottom])
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr::OcrLine;

    /// 글자마다 폭 20, 높이 20. `gaps[i]` = i번째 글자 앞의 빈 폭
    fn line(text: &str, gaps: &[f32]) -> OcrLine {
        let mut x = 0.0;
        let mut boxes = Vec::new();
        for (i, _) in text.chars().enumerate() {
            x += gaps.get(i).copied().unwrap_or(0.0);
            boxes.push([x, 0.0, x + 20.0, 20.0]);
            x += 20.0;
        }
        OcrLine {
            text: text.to_string(),
            confidence: 1.0,
            poly: [[0.0, 0.0], [x, 0.0], [x, 20.0], [0.0, 20.0]],
            char_boxes: boxes,
        }
    }

    fn kinds(lines: Vec<OcrLine>) -> Vec<Kind> {
        let page = OcrPage {
            width: 1000,
            height: 100,
            lines,
            replaced: Vec::new(),
        };
        find_labels(&page, &super::super::fields::keys())
            .into_iter()
            .map(|h| h.kind)
            .collect()
    }

    #[test]
    fn labels_must_stand_alone() {
        // 넓게 벌려 쓴 이름, 괄호 덧말, 번호 기호
        assert_eq!(kinds(vec![line("성명", &[0.0, 60.0])]), vec![Kind::Name]);
        assert_eq!(kinds(vec![line("성명(한자)", &[])]), vec![Kind::Name]);
        assert_eq!(kinds(vec![line("①주민등록번호", &[])]), vec![Kind::Rrn]);
        // 한 줄에 칸 이름 둘 (사이가 벌어짐)
        assert_eq!(
            kinds(vec![line("성명주소", &[0.0, 0.0, 200.0, 0.0])]),
            vec![Kind::Name, Kind::Address]
        );
        // 긴 이름이 먼저
        assert_eq!(kinds(vec![line("전자우편주소", &[])]), vec![Kind::Email]);
        // 안내문 속 낱말은 아니다
        assert!(kinds(vec![line("성명을적습니다", &[])]).is_empty());
        assert!(kinds(vec![line("신청인의주소지", &[])]).is_empty());
    }

    #[test]
    fn labels_split_over_lines_are_joined() {
        // "가족" / "수당" 이 같은 칸에 두 줄로, 옆 칸에는 "기본급"
        let mut top = line("가족기본급", &[0.0, 0.0, 100.0]);
        let mut bottom = line("수당", &[]);
        for b in &mut top.char_boxes {
            b[1] += 100.0;
            b[3] += 100.0;
        }
        for b in &mut bottom.char_boxes {
            b[1] += 125.0;
            b[3] += 125.0;
        }
        top.poly = [[0.0, 100.0], [200.0, 100.0], [200.0, 120.0], [0.0, 120.0]];
        bottom.poly = [[0.0, 125.0], [40.0, 125.0], [40.0, 145.0], [0.0, 145.0]];
        let page = OcrPage {
            width: 1000,
            height: 300,
            lines: vec![top, bottom],
            replaced: Vec::new(),
        };
        let hits = find_labels(&page, &super::super::fields::keys());
        let got: Vec<(Kind, [f32; 4])> = hits.iter().map(|h| (h.kind, h.rect)).collect();
        assert_eq!(
            got,
            vec![
                (Kind::Allowance, [0.0, 100.0, 40.0, 145.0]),
                (Kind::WageMonth, [140.0, 100.0, 200.0, 120.0]),
            ]
        );
        // 여러 줄 이름도 글자 크기는 한 줄 높이로 잰다
        assert_eq!(hits[0].height(), 20.0);
        assert!(hits[0].stacked() && !hits[1].stacked());
    }

    #[test]
    fn free_space_crosses_one_cell_border() {
        let mut img = RgbImage::from_pixel(600, 60, image::Rgb([255, 255, 255]));
        // 이름 칸 오른쪽 칸막이 선(x=120), 그 옆 칸의 다른 글자(x=400~)
        for y in 0..60 {
            img.put_pixel(120, y, image::Rgb([0, 0, 0]));
        }
        for y in 25..35 {
            for x in 400..420 {
                img.put_pixel(x, y, image::Rgb([0, 0, 0]));
            }
        }
        let hit = LabelHit::new(Kind::Name, [40.0, 20.0, 100.0, 40.0]);
        let (a, b) = free_right(&img, &hit);
        assert!(a > 120 && a < 135, "{a}");
        assert_eq!(b, 400);
        assert!(blank(&img, [a, 20, b, 40]));
        assert!(!blank(&img, [a, 20, b + 5, 40]));
    }

    #[test]
    fn header_label_finds_the_cell_below() {
        let black = image::Rgb([0, 0, 0]);
        let mut img = RgbImage::from_pixel(400, 200, image::Rgb([255, 255, 255]));
        // 머리글 칸(y 10~50)과 그 아래 값 칸(y 50~110), 세로선 x=20·180
        for x in 20..=180 {
            for y in [10, 50, 110] {
                img.put_pixel(x, y, black);
            }
        }
        for y in 10..=110 {
            for x in [20, 180] {
                img.put_pixel(x, y, black);
            }
        }
        let hit = LabelHit::new(Kind::Name, [60.0, 20.0, 140.0, 40.0]);
        let c = cell_below(&img, &hit).unwrap();
        assert!(
            c[0] > 20 && c[0] <= 24 && c[2] < 180 && c[2] >= 176,
            "{c:?}"
        );
        assert!(c[1] > 50 && c[3] < 110 && c[3] - c[1] >= 50, "{c:?}");
        assert!(blank(&img, c));
        // 밑에 가로선이 없으면 아래 칸도 없다
        let free = LabelHit::new(Kind::Name, [220.0, 20.0, 300.0, 40.0]);
        assert!(cell_below(&img, &free).is_none());
        // 옆이 선이 아니라 글자로 막힌 빈틈은 칸이 아니다 (x=20의 선 대신 글자 한 덩어리)
        let mut text_side = img.clone();
        for y in 51..110 {
            text_side.put_pixel(20, y, image::Rgb([255, 255, 255]));
        }
        for y in 70..90 {
            for x in 22..40 {
                text_side.put_pixel(x, y, black);
            }
        }
        assert!(cell_below(&text_side, &hit).is_none());
        // 아래 칸이 이름보다 좁으면 다른 열이다
        let wide = LabelHit::new(Kind::Name, [30.0, 20.0, 170.0, 40.0]);
        for y in 50..=110 {
            img.put_pixel(100, y, black);
        }
        assert!(cell_below(&img, &wide).is_none());
    }
}
