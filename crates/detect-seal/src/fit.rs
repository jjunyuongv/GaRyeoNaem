//! 마스킹 박스 규격 맞추기 (팩 `[mask] fit`): 쪽마다 규격 높이를 잉크로 뽑아, 모든 마스킹 박스가 그 높이 가운데 하나를 쓰게 한다
//!
//! OCR 줄 박스 높이는 같은 글꼴에서도 줄마다 다르다 (글자 높이 30px인 쪽에서 42~58px). 여기에 줄 높이 비율 여백을
//! 붙이면 줄마다 69px·87px로 달라지고, 이웃 줄에 닿는 조각만 잘려 계단 모양이 된다. 또 같은 자리에 출처가 다른
//! 사각형(서명란·이름 칸·잉크·줄 메움)이 조금씩 다른 높이로 겹쳐 덩어리로 보인다. 그래서 줄 박스가 아니라 잉크로 잰다
//!
//! - 쪽 기본 글자 높이 G ([`Marks::glyph_h`]): 인쇄 OCR 줄마다 줄 4점 안 잉크의 높이를 재서 중앙값. 여백·간격·단계는 모두 G 배수
//! - 묶음: 같은 행(기울기를 뺀 중심 높이 차 ≤ G × 0.6)이고 가로로 맞닿거나 겹친 글자 사각형들. 잉크에서 나온 사각형은
//!   가장 가까운 글자 묶음 하나에만, 그 묶음이 `step_g` × G 넘게 커지지 않을 때만 붙인다. 겹친다고 다 묶으면 손글씨가
//!   빽빽한 양식에서 세 행이 한 덩어리가 된다 (dev_s41 s41_0009 2쪽)
//! - 묶음이 덮어야 할 높이: 사각형 안 잉크의 위아래 끝 ± `pad_g` × G. 잉크에서 나온 사각형(서명란·빈 값·서명 줄 이름·
//!   잉크·전화 칸)도 다시 잰다 — 그 사각형의 여백(H × 0.2)을 그대로 두면 도장 박스가 윗줄 키 글자("연락처 :")의 아래 절반을
//!   덮는다. 잉크를 못 찾으면 원래 범위. 사각형 안 잉크는 모두 센다. 이웃 인쇄 줄 박스 안의 잉크를 빼면, 손글씨가 아랫줄
//!   박스에 걸친 자리에서 아래 획이 드러난다 (AI Hub 견본 a2_00011 1쪽 이름)
//! - 작은 조각: 이웃 행의 도장·서명이 빈 칸으로 넘어와 따로 잡힌 높이 G 이하의 잉크 사각형. 위아래로 붙은 묶음에 넣되,
//!   그 묶음이 `step_g` × G 넘게 커지면 넣지 않는다
//! - 쪽 규격 높이
//!   - 글자: 적힌 높이가 G × 1.15 이하인 묶음은 모두 G + 위아래 여백. 인쇄 글자 막대는 내용(숫자만, 괄호 포함)에 상관없이
//!     한 높이가 된다. 가운데는 그 묶음의 잉크 가운데
//!   - 그보다 큰 묶음(손글씨·서명): 덮어야 할 높이를 작은 것부터 늘어놓고, 가장 작은 것과의 차가 `step_g` × G 이하인 것끼리
//!     한 단계로 묶는다. 단계의 높이 = 그 안에서 가장 큰 값 (위아래로 `step_g` × G / 2까지만 커짐). 도장처럼 큰 것은 자기 높이
//!   - 쪽에서 가장 큰 손글씨 높이에 모두 맞추면 안 된다 — 작은 손글씨 행이 윗줄 사업주 전화까지 덮었다 (dev_s41 s41_0011 1쪽).
//!     인쇄 글자까지 단계로 묶어도 안 된다 — 줄마다 조금씩 커져 가린 넓이가 줄 박스에 여백을 붙이던 때와 같아졌다
//! - 한 묶음의 사각형은 같은 위아래 범위를 쓴다. 다만 커지는 데 한도가 있다
//!   - 글자 사각형: 원래 범위에서 `pad_g` × G까지, 그것도 가로로 겹치는 같은 묶음 글자 사각형의 원래 범위가 거기까지
//!     나가 있을 때만. 원래 범위는 이웃 줄에서 멈춘 것이라 더 넓히면 이웃 줄을 덮는다 (dev_s41 s41_0011 1쪽,
//!     dev5_s53 s53_0015 2쪽 사업주 전화). 아예 못 커지게 하면 이웃 줄에서 잘린 조각만 5px쯤 낮아져 다시 계단이 된다
//!   - 잉크 사각형: 자기 원래 범위 ± `step_g` × G, 그리고 자기 폭의 80% 이상을 덮는 글자 사각형이 차지한 범위까지.
//!     가로로 겹치는 잉크 사각형끼리는 범위를 합친다
//! - 좌우는 그대로. 서명란·잉크 사각형만 가장자리에서 이어지는 획(서명 꼬리)을 따라 `tail_g` × G까지 넓힌다
//! - 묶음에서 적힌 것을 하나도 못 찾으면 그대로 둔다 (연한 글씨를 잉크로 못 본 경우)

use crate::tight::{MIN_PIXELS, Marks, in_quad};

/// 인쇄 줄을 하나도 못 찾았을 때 기본 글자 높이로 쓰는 표준 줄 높이 H의 비율 (줄 박스 43~58px에 글자 30px)
const GLYPH_OF_LINE: f32 = 0.6;
/// 글자 묶음으로 보는 적힌 높이 한도 (G 배수). 괄호·받침으로 조금 큰 행까지. 이 묶음은 모두 높이 G + 여백을 쓴다
const TEXT_MAX_G: f32 = 1.15;
/// 같은 행의 두 사각형이 맞닿았다고 보는 가로 간격 한도 (G 배수)
const TOUCH_G: f32 = 0.2;
/// 같은 행으로 보는 중심 높이 차 한도 (G 배수). 줄 간격은 G의 1.3배 이상이라 이웃 행은 넘는다
const ROW_G: f32 = 0.6;
/// 작은 조각이 위아래로 붙은 사각형의 묶음에 들어가는 기준: 조각 폭의 이 비율 이상이 가로로 겹침
const CHIP_X_IN: f32 = 0.8;
/// 작은 조각과 사각형 사이 세로 간격 한도 (G 배수)
const CHIP_GAP_G: f32 = 0.2;
/// 잉크 사각형이 글자 사각형의 범위를 따라가는 기준: 글자 사각형이 잉크 사각형 폭의 이 비율 이상을 덮음
const FOLLOW_MIN: f32 = 0.8;
/// 서명 꼬리를 따라갈 때 건너뛰는 빈 열 수
const TAIL_GAP: usize = 3;

/// 규격 맞추기 설정 (팩 `[mask]`)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitOptions {
    /// 글자 위아래 여백 (G 배수)
    pub pad_g: f32,
    /// 높이 차가 이 값 이하인 묶음끼리 같은 규격 높이를 쓴다 (G 배수)
    pub step_g: f32,
    /// 서명 꼬리를 따라 좌우로 넓히는 한도 (G 배수, 0 = 끔)
    pub tail_g: f32,
}

/// 마스킹 박스의 종류 (출처에서 정한다)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxKind {
    /// OCR 글자 박스에서 나온 것 (탐지·필드·줄 메움 등)
    Text,
    /// 잉크에서 나온 것 (빈 값·서명 줄 이름·전화 칸)
    Ink,
    /// 잉크에서 나온 것 가운데 가장자리 획을 따라 넓혀도 되는 것 (서명란·잉크)
    Stroke,
}

fn mid_x(r: &[f32; 4]) -> f32 {
    (r[0] + r[2]) / 2.0
}

impl Marks {
    /// 줄 4점 안 잉크의 높이 (줄 기울기를 뺀 값). 잉크가 거의 없으면 None
    fn quad_ink_h(&self, q: &[[f32; 2]; 4], b: &[f32; 4]) -> Option<f32> {
        let dx = q[1][0] - q[0][0];
        let s = if dx > 1.0 {
            (q[1][1] - q[0][1]) / dx
        } else {
            0.0
        };
        let x0 = b[0].max(0.0) as usize;
        let y0 = b[1].max(0.0) as usize;
        let x1 = (b[2].ceil().max(0.0) as usize).min(self.w);
        let y1 = (b[3].ceil().max(0.0) as usize).min(self.h);
        let (mut n, mut top, mut bot) = (0, f32::MAX, f32::MIN);
        for y in y0..y1 {
            for x in x0..x1 {
                if self.all[y * self.w + x] && in_quad(q, x as f32 + 0.5, y as f32 + 0.5) {
                    let v = y as f32 - s * (x as f32 - b[0]);
                    n += 1;
                    top = top.min(v);
                    bot = bot.max(v);
                }
            }
        }
        (n >= MIN_PIXELS).then_some(bot - top + 1.0)
    }

    /// 쪽 기본 글자 높이 G: 인쇄 OCR 줄마다 잰 잉크 높이의 중앙값. 인쇄 줄에서 잉크를 못 찾으면 None
    pub fn glyph_h(&self) -> Option<f32> {
        let mut hs: Vec<f32> = self
            .lines
            .iter()
            .filter(|(_, _, printed)| *printed)
            .filter_map(|(q, b, _)| self.quad_ink_h(q, b))
            .collect();
        hs.sort_by(f32::total_cmp);
        hs.get(hs.len() / 2).copied()
    }

    /// 두 사각형이 가로로 맞닿아 있고 같은 행이면 중심 높이 차, 아니면 None.
    /// 같은 행 = 기울기를 뺀 중심 높이 차가 G × [`ROW_G`] 이하. 사각형 높이에 비례한 기준([`Marks::same_row`])은 키 큰
    /// 잉크 사각형이 섞이면 느슨해진다
    fn near(&self, a: &[f32; 4], b: &[f32; 4], g: f32) -> Option<f32> {
        let yc = |r: &[f32; 4]| (r[1] + r[3]) / 2.0 - self.slope * mid_x(r);
        let d = (yc(a) - yc(b)).abs();
        (a[0].max(b[0]) - a[2].min(b[2]) <= TOUCH_G * g && d <= ROW_G * g).then_some(d)
    }

    /// 사각형 하나가 덮어야 할 위아래 범위 (기울기만큼 뺀 높이): 안에 있는 잉크의 위아래 끝 ± `pad`.
    /// 잉크를 못 찾으면 잉크에서 나온 사각형은 원래 범위, 글자 사각형은 None
    fn need(&self, r: [f32; 4], kind: BoxKind, pad: f32) -> Option<(f32, f32)> {
        let lift = self.slope * mid_x(&r);
        match self.bounds(r, None) {
            Some(b) => Some((b[1] - pad - lift, b[3] + pad - lift)),
            None if kind != BoxKind::Text => Some((r[1] - lift, r[3] - lift)),
            None => None,
        }
    }

    /// 묶음과 묶음마다 덮어야 할 범위.
    ///
    /// 글자 사각형끼리는 같은 행에서 이어진 것을 모두 한 묶음으로 한다. 잉크 사각형은 가장 가까운 글자 묶음 하나에만,
    /// 그 묶음이 `step`px 넘게 커지지 않을 때만 붙인다. 반 줄 어긋난 잉크 사각형이 윗행과 아랫행을 이어 주거나 묶음을
    /// 두 행 높이로 키우면, 줄 간격이 좁은 양식에서 여러 행이 한 덩어리가 된다 (dev_s41 s41_0009 1쪽, s41_0011 4쪽).
    /// 못 붙은 잉크 사각형은 혼자 한 묶음
    #[allow(clippy::type_complexity)]
    fn groups(
        &self,
        rects: &[[f32; 4]],
        kinds: &[BoxKind],
        g: f32,
        pad: f32,
        step: f32,
    ) -> (Vec<Vec<usize>>, Vec<Option<(f32, f32)>>) {
        let text: Vec<usize> = (0..rects.len())
            .filter(|&i| kinds[i] == BoxKind::Text)
            .collect();
        let mut root: Vec<usize> = (0..rects.len()).collect();
        fn find(root: &mut [usize], mut i: usize) -> usize {
            while root[i] != i {
                root[i] = root[root[i]];
                i = root[i];
            }
            i
        }
        for (n, &i) in text.iter().enumerate() {
            for &j in &text[n + 1..] {
                if self.near(&rects[i], &rects[j], g).is_some() {
                    let (a, b) = (find(&mut root, i), find(&mut root, j));
                    root[a.max(b)] = a.min(b);
                }
            }
        }
        let mut groups: Vec<Vec<usize>> = vec![Vec::new(); rects.len()];
        for &i in &text {
            let r = find(&mut root, i);
            groups[r].push(i);
        }
        groups.retain(|v| !v.is_empty());
        let union = |a: Option<(f32, f32)>, b: Option<(f32, f32)>| match (a, b) {
            (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
            (a, b) => a.or(b),
        };
        let mut needs: Vec<Option<(f32, f32)>> = groups
            .iter()
            .map(|group| {
                group
                    .iter()
                    .fold(None, |n, &i| union(n, self.need(rects[i], kinds[i], pad)))
            })
            .collect();
        let text_groups = groups.len();
        for i in (0..rects.len()).filter(|&i| kinds[i] != BoxKind::Text) {
            let own = self.need(rects[i], kinds[i], pad);
            // 가장 가까운 글자 묶음
            let best = (0..text_groups)
                .filter_map(|k| {
                    groups[k]
                        .iter()
                        .filter(|&&j| kinds[j] == BoxKind::Text)
                        .filter_map(|&j| self.near(&rects[i], &rects[j], g))
                        .min_by(f32::total_cmp)
                        .map(|d| (d, k))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0));
            let fits = |k: usize| match (own, needs[k]) {
                (Some((ct, cb)), Some((t, b))) => t - ct <= step && cb - b <= step,
                _ => false,
            };
            match best {
                Some((_, k)) if fits(k) => {
                    needs[k] = union(needs[k], own);
                    groups[k].push(i);
                }
                _ => {
                    groups.push(vec![i]);
                    needs.push(own);
                }
            }
        }
        (groups, needs)
    }

    /// 작은 조각(혼자인 잉크 사각형, 높이 G 이하)을 위아래로 붙은 묶음에 넣는다. 그 묶음이 `step`px 넘게 커지면 넣지 않는다
    fn attach_chips(
        &self,
        rects: &[[f32; 4]],
        kinds: &[BoxKind],
        groups: &mut [Vec<usize>],
        needs: &mut [Option<(f32, f32)>],
        g: f32,
        step: f32,
    ) {
        for k in 0..groups.len() {
            let [i] = groups[k][..] else { continue };
            let c = rects[i];
            let Some((ct, cb)) = needs[k] else { continue };
            if kinds[i] == BoxKind::Text || c[3] - c[1] > g {
                continue;
            }
            // 가로로 가장 많이 겹치는 묶음
            let mut best: Option<(f32, usize)> = None;
            for (j, group) in groups.iter().enumerate() {
                if j == k || needs[j].is_none() {
                    continue;
                }
                for &m in group {
                    let m = rects[m];
                    let xov = c[2].min(m[2]) - c[0].max(m[0]);
                    let ygap = c[1].max(m[1]) - c[3].min(m[3]);
                    if xov >= CHIP_X_IN * (c[2] - c[0])
                        && ygap <= CHIP_GAP_G * g
                        && best.is_none_or(|(v, _)| xov > v)
                    {
                        best = Some((xov, j));
                    }
                }
            }
            let Some((_, j)) = best else { continue };
            let Some((t, b)) = needs[j] else { continue };
            if t - ct <= step && cb - b <= step {
                needs[j] = Some((t.min(ct), b.max(cb)));
                needs[k] = None;
                groups[j].push(i);
                groups[k].clear();
            }
        }
    }

    /// 사각형 좌우 가장자리에서 바깥으로 이어지는 잉크(인쇄 줄 안은 빼고)를 따라 `limit`px까지 넓힌 x 범위
    fn reach(&self, r: [f32; 4], limit: f32, pad: f32) -> (f32, f32) {
        let y0 = r[1].max(0.0) as usize;
        let y1 = (r[3].ceil().max(0.0) as usize).min(self.h);
        let printed: Vec<&[[f32; 2]; 4]> = self
            .lines
            .iter()
            .filter(|(_, b, p)| *p && b[1] < r[3] && r[1] < b[3])
            .map(|(q, _, _)| q)
            .collect();
        let inked = |x: usize| {
            (y0..y1).any(|y| {
                self.all[y * self.w + x]
                    && !printed
                        .iter()
                        .any(|q| in_quad(q, x as f32 + 0.5, y as f32 + 0.5))
            })
        };
        let n = limit.max(0.0) as usize;
        // 오른쪽
        let start = (r[2].max(0.0) as usize).min(self.w);
        let (mut last, mut gap) = (None, 0);
        for x in start..(start + n).min(self.w) {
            if inked(x) {
                last = Some(x);
                gap = 0;
            } else {
                gap += 1;
                if gap > TAIL_GAP {
                    break;
                }
            }
        }
        let right = last.map_or(r[2], |x| (x as f32 + 1.0 + pad).max(r[2]));
        // 왼쪽
        let start = (r[0].max(0.0) as usize).min(self.w);
        let (mut last, mut gap) = (None, 0);
        for x in (start.saturating_sub(n)..start).rev() {
            if inked(x) {
                last = Some(x);
                gap = 0;
            } else {
                gap += 1;
                if gap > TAIL_GAP {
                    break;
                }
            }
        }
        let left = last.map_or(r[0], |x| (x as f32 - pad).min(r[0]));
        (left, right)
    }

    /// 마스킹 박스들을 쪽 규격 높이에 맞춘다 → 같은 순서·같은 개수
    pub fn fit(&self, rects: &[[f32; 4]], kinds: &[BoxKind], o: &FitOptions) -> Vec<[f32; 4]> {
        let g = self.glyph_h().unwrap_or(GLYPH_OF_LINE * self.std_h);
        let (pad, step) = (o.pad_g * g, o.step_g * g);
        // 묶음마다 덮어야 할 위아래 범위. 기울어진 쪽에서도 견줄 수 있게 사각형 가운데 x에서 기울기만큼 뺀 높이로 모은다
        let (mut groups, mut needs) = self.groups(rects, kinds, g, pad, step);
        self.attach_chips(rects, kinds, &mut groups, &mut needs, g, step);
        // 쪽 규격 높이. 글자 묶음(적힌 높이 ≤ G × TEXT_MAX_G)은 모두 G + 여백. 그보다 큰 묶음은 높이가 비슷한 것끼리
        // 한 단계 (단계 안에서 가장 큰 값)
        let height = |k: usize| needs[k].map_or(0.0, |(top, bot)| bot - top);
        let text_h = g + 2.0 * pad;
        let mut levels = vec![text_h; groups.len()];
        let mut order: Vec<usize> = (0..groups.len())
            .filter(|&k| height(k) > TEXT_MAX_G * g + 2.0 * pad)
            .collect();
        order.sort_by(|a, b| height(*a).total_cmp(&height(*b)));
        let mut from = 0;
        for at in 0..order.len() {
            if height(order[at]) - height(order[from]) > step {
                from = at;
            }
            for &k in &order[from..=at] {
                levels[k] = height(order[at]);
            }
        }
        let mut out = rects.to_vec();
        for (k, group) in groups.iter().enumerate() {
            let Some((top, bot)) = needs[k] else { continue };
            // 글자 묶음은 줄어들 수도 있다 (괄호처럼 조금 큰 글자가 있는 행: 여백이 그만큼 준다)
            let grow = (levels[k] - (bot - top)) / 2.0;
            let (top, bot) = (top - grow, bot + grow);
            // 커지는 한도 (기울기를 빼지 않은 실제 높이로 잰다 — 줄마다 기울기가 다른 사진 쪽에서도 그 자리의 범위만 보게).
            // - 글자 사각형: 원래 범위에서 `pad`까지, 그것도 가로로 겹치는 같은 묶음 글자 사각형의 원래 범위가 거기까지
            //   나가 있을 때만. 원래 범위는 이웃 줄에서 멈춘 것이라 더 넓히면 이웃 줄을 덮는다 (dev_s41 s41_0011 1쪽,
            //   dev5_s53 s53_0015 2쪽 사업주 전화). 아예 못 커지게 하면 이웃 줄에서 잘린 조각만 5px쯤 낮아져 계단이 된다
            // - 잉크 사각형: 자기 원래 범위 ± `step`, 그리고 가로로 겹치는 글자 사각형이 차지한 범위까지.
            //   가로로 겹치는 잉크 사각형끼리는 범위를 합친다 (도장 위아래 조각과 서명이 직사각형 하나로 보이게)
            let overlap = |a: &[f32; 4], b: &[f32; 4]| a[0] < b[2] && b[0] < a[2];
            let (texts, inks): (Vec<usize>, Vec<usize>) = group
                .iter()
                .copied()
                .partition(|&i| kinds[i] == BoxKind::Text);
            for &i in &texts {
                let r = rects[i];
                let lift = self.slope * mid_x(&r);
                let (mut l0, mut l1) = (r[1], r[3]);
                for &j in texts.iter().filter(|&&j| overlap(&r, &rects[j])) {
                    l0 = l0.min(rects[j][1]);
                    l1 = l1.max(rects[j][3]);
                }
                let (l0, l1) = (l0.max(r[1] - pad), l1.min(r[3] + pad));
                let (t, b) = ((top + lift).max(l0), (bot + lift).min(l1));
                if b > t {
                    out[i] = [r[0], t, r[2], b];
                }
            }
            let ranges: Vec<Option<(f32, f32)>> = inks
                .iter()
                .map(|&i| {
                    let r = rects[i];
                    let lift = self.slope * mid_x(&r);
                    let (mut l0, mut l1) = (r[1] - step, r[3] + step);
                    // 글자 사각형을 따라가는 것은 그 글자 사각형이 이 잉크 사각형 폭의 대부분을 덮을 때만. 줄 전체에 걸친
                    // 넓은 잉크 사각형이 한쪽 끝 조각의 높이를 줄 전체로 가져가지 않게 (dev5_s53 s53_0015 2쪽)
                    for &j in &texts {
                        let cover = r[2].min(rects[j][2]) - r[0].max(rects[j][0]);
                        if cover >= FOLLOW_MIN * (r[2] - r[0]) {
                            l0 = l0.min(out[j][1]);
                            l1 = l1.max(out[j][3]);
                        }
                    }
                    let (t, b) = ((top + lift).max(l0), (bot + lift).min(l1));
                    (b > t).then_some((t, b))
                })
                .collect();
            for (n, &i) in inks.iter().enumerate() {
                let r = rects[i];
                let Some((mut t, mut b)) = ranges[n] else {
                    continue;
                };
                for (m, &j) in inks.iter().enumerate() {
                    if let (true, Some((tj, bj))) = (overlap(&r, &rects[j]), ranges[m]) {
                        t = t.min(tj);
                        b = b.max(bj);
                    }
                }
                out[i] = [r[0], t, r[2], b];
                if kinds[i] == BoxKind::Stroke && o.tail_g > 0.0 {
                    // 꼬리는 이미 가려진 자리의 끝에서부터 따라간다: 이 사각형에 닿아 있고 `tail` 안에서 끝나는 같은 묶음
                    // 사각형이 있으면 그 끝이 출발점. 자기 끝에서 출발하면 한도를 이미 가려진 자리에서 다 써 버린다
                    let tail = o.tail_g * g;
                    let (mut s0, mut s1) = (r[0], r[2]);
                    for &j in group {
                        let m = rects[j];
                        if m[0] <= r[2] && m[2] <= r[2] + tail {
                            s1 = s1.max(m[2]);
                        }
                        if m[2] >= r[0] && m[0] >= r[0] - tail {
                            s0 = s0.min(m[0]);
                        }
                    }
                    let (x0, x1) = self.reach([s0, t, s1, b], tail, pad);
                    if x0 < s0 {
                        out[i][0] = x0;
                    }
                    if x1 > s1 {
                        out[i][2] = x1;
                    }
                }
            }
        }
        out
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

    fn opts() -> FitOptions {
        FitOptions {
            pad_g: 0.2,
            step_g: 0.3,
            tail_g: 1.5,
        }
    }

    fn line(text: &str, r: [f32; 4], confidence: f32) -> OcrLine {
        OcrLine {
            text: text.into(),
            confidence,
            poly: [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]],
            char_boxes: vec![],
        }
    }

    /// 글자처럼 짧게 끊긴 잉크 (세로 줄무늬 — 가로로 이어지지 않아 표 선으로 보지 않음)
    fn ink(img: &mut RgbImage, r: [u32; 4]) {
        for y in r[1]..r[3] {
            for x in (r[0]..r[2]).step_by(2) {
                img.put_pixel(x, y, Rgb([30, 30, 30]));
            }
        }
    }

    /// 줄 박스 높이는 30·40으로 다르지만 글자 높이는 모두 20인 인쇄 줄 셋 + 글자 높이 34인 손글씨 줄 하나.
    /// 글자 막대 높이 U = 20 + 위아래 4 = 28
    fn page() -> (RgbImage, OcrPage) {
        let mut img = RgbImage::from_pixel(700, 600, Rgb([250, 250, 245]));
        ink(&mut img, [100, 55, 501, 75]);
        ink(&mut img, [100, 130, 501, 150]);
        ink(&mut img, [100, 205, 501, 225]);
        ink(&mut img, [100, 283, 501, 317]);
        let page = OcrPage {
            width: 700,
            height: 600,
            replaced: Vec::new(),
            lines: vec![
                line("주소: 가나다", [100.0, 50.0, 501.0, 80.0], 0.99),
                line("주소: 라마바", [100.0, 120.0, 501.0, 160.0], 0.99),
                line("전화: 1234", [100.0, 200.0, 501.0, 230.0], 0.99),
                line("이름: 손글씨", [100.0, 275.0, 501.0, 325.0], 0.5),
            ],
        };
        (img, page)
    }

    fn marks(img: &RgbImage, page: &OcrPage) -> Marks {
        Marks::new(img, page, &ink_opts(), 40).unwrap()
    }

    #[test]
    fn printed_rows_get_one_height_from_ink_not_from_line_boxes() {
        let (img, page) = page();
        let m = marks(&img, &page);
        assert_eq!(m.glyph_h(), Some(20.0));
        // 여백을 붙인 탐지 사각형: 높이 48 (줄 박스 30), 높이 64 (줄 박스 40), 이웃 줄에서 잘린 조각 높이 34
        let rects = [
            [200.0, 41.0, 400.0, 89.0],
            [200.0, 108.0, 300.0, 172.0],
            [300.0, 120.0, 400.0, 154.0],
        ];
        let out = m.fit(&rects, &[BoxKind::Text; 3], &opts());
        // 모두 글자 높이 20 + 위아래 4
        assert_eq!(out[0], [200.0, 51.0, 400.0, 79.0]);
        assert_eq!(out[1], [200.0, 126.0, 300.0, 154.0]);
        assert_eq!(out[2], [300.0, 126.0, 400.0, 154.0]);
    }

    #[test]
    fn rows_of_similar_height_share_the_larger_height() {
        let (mut img, mut page) = page();
        // 높이 16짜리 숫자만 있는 행 (y 352~368), 높이 8짜리 작은 글씨 행 (y 420~428), 괄호가 있어 높이 22인 행 (y 500~522)
        ink(&mut img, [100, 500, 301, 522]);
        ink(&mut img, [100, 352, 301, 368]);
        ink(&mut img, [100, 420, 301, 428]);
        page.lines
            .push(line("1234", [100.0, 345.0, 301.0, 375.0], 0.99));
        let m = marks(&img, &page);
        let rects = [
            [200.0, 41.0, 400.0, 89.0],
            [120.0, 340.0, 280.0, 380.0],
            [120.0, 410.0, 280.0, 440.0],
            [120.0, 490.0, 280.0, 532.0],
        ];
        let out = m.fit(&rects, &[BoxKind::Text; 4], &opts());
        // 적힌 높이가 G × 1.15 = 23 이하면 모두 글자 묶음: 높이 20 + 위아래 4, 가운데는 잉크 가운데
        assert_eq!(out[0], [200.0, 51.0, 400.0, 79.0]);
        assert_eq!(out[1], [120.0, 346.0, 280.0, 374.0]);
        assert_eq!(out[2], [120.0, 410.0, 280.0, 438.0]);
        assert_eq!(out[3], [120.0, 497.0, 280.0, 525.0]);
        // 잉크가 없는 묶음은 그대로
        let blank = [[520.0, 200.0, 650.0, 230.0]];
        assert_eq!(m.fit(&blank, &[BoxKind::Text], &opts()), blank);
    }

    #[test]
    fn handwriting_rows_and_sign_cells_share_one_height() {
        let (mut img, mut page) = page();
        // 손글씨 행 둘 (적힌 높이 34, 30) + 서명 칸 (잉크 높이 32, 사각형은 잉크에 여백 10을 붙인 범위)
        ink(&mut img, [100, 345, 301, 375]);
        ink(&mut img, [100, 400, 201, 432]);
        page.lines
            .push(line("주소: 손글씨", [100.0, 340.0, 301.0, 380.0], 0.5));
        let m = marks(&img, &page);
        let rects = [
            [200.0, 260.0, 400.0, 340.0],
            [120.0, 335.0, 280.0, 385.0],
            [100.0, 390.0, 201.0, 442.0],
        ];
        let out = m.fit(
            &rects,
            &[BoxKind::Text, BoxKind::Text, BoxKind::Stroke],
            &opts(),
        );
        // 덮어야 할 높이 42·38·40 → 모두 한 단계(42). 서명 칸도 잉크로 다시 재서 가운데를 맞춘다
        assert_eq!(out[0], [200.0, 279.0, 400.0, 321.0]);
        assert_eq!(out[1], [120.0, 339.0, 280.0, 381.0]);
        assert_eq!(out[2], [100.0, 395.0, 201.0, 437.0]);
        // 인쇄 글자 행(28)은 손글씨 단계에 끌려가지 않는다
        let both = [[200.0, 41.0, 400.0, 89.0], [200.0, 260.0, 400.0, 340.0]];
        let out = m.fit(&both, &[BoxKind::Text; 2], &opts());
        assert_eq!(out[0], [200.0, 51.0, 400.0, 79.0]);
        assert_eq!(out[1], [200.0, 279.0, 400.0, 321.0]);
    }

    #[test]
    fn handwriting_stroke_inside_next_line_box_is_covered() {
        let (mut img, mut page) = page();
        // 손글씨 아래 획이 아랫줄(인쇄 줄, y 325~355) 박스에 걸쳐 있다
        ink(&mut img, [300, 317, 331, 329]);
        ink(&mut img, [100, 332, 281, 350]);
        page.lines
            .push(line("아랫줄", [100.0, 325.0, 501.0, 355.0], 0.99));
        let m = marks(&img, &page);
        let out = m.fit(&[[200.0, 260.0, 400.0, 330.0]], &[BoxKind::Text], &opts());
        // 아래 획(329까지)을 덮되 원래 범위(330) 밖으로는 안 나감
        assert_eq!(out[0], [200.0, 279.0, 400.0, 330.0]);
    }

    #[test]
    fn stamp_group_becomes_one_rectangle_and_follows_sign_tail() {
        let (mut img, page) = page();
        // 도장·서명 (y 426~500) + 끝에서 이어지는 꼬리 (x 300~315)
        ink(&mut img, [200, 426, 301, 500]);
        ink(&mut img, [300, 470, 316, 474]);
        let m = marks(&img, &page);
        // 줄 박스에서 나온 글자 사각형 + 그 위로 넘어간 부분만 잡힌 작은 조각 (높이 10) + 잉크 사각형
        let rects = [
            [200.0, 432.0, 300.0, 504.0],
            [240.0, 422.0, 300.0, 432.0],
            [196.0, 440.0, 290.0, 500.0],
        ];
        let kinds = [BoxKind::Text, BoxKind::Ink, BoxKind::Stroke];
        let out = m.fit(&rects, &kinds, &opts());
        // 조각이 아래 묶음에 들어간다 (잉크 윗변 426 − 4 ~ 아랫변 500 + 4). 글자 사각형은 원래 범위 그대로
        assert_eq!(out[0], [200.0, 432.0, 300.0, 504.0]);
        assert_eq!(out[1], [240.0, 422.0, 300.0, 504.0]);
        // 잉크 사각형은 겹치는 조각의 범위와 합쳐지고 꼬리 끝(315) + 여백 4까지 넓어져, 직사각형 하나로 덮는다
        assert_eq!(out[2], [196.0, 422.0, 319.0, 504.0]);
        // 위로 많이 넘어간 조각(묶음이 G × 0.3 = 6 넘게 커짐)은 따로 둔다
        ink(&mut img, [240, 414, 301, 426]);
        let m = marks(&img, &page);
        let far = [rects[0], [240.0, 410.0, 300.0, 426.0], rects[2]];
        let out = m.fit(&far, &kinds, &opts());
        // 혼자 남은 조각은 글자 높이(28)를 쓰되 원래 범위(410~426)에서 6까지만 커진다
        assert_eq!((out[1][1], out[1][3]), (406.0, 432.0));
        assert_eq!((out[2][1], out[2][3]), (432.0, 504.0));
    }
}
