//! 값 바로 앞의 칸 이름 찾기 (0.3.0).
//!
//! OCR은 인쇄된 칸 이름과 그 뒤에 쓴 값을 한 줄로 읽는다 ("주소서울서초구 동광로 135", "성\t명박은영").
//! - NER은 그 줄을 칸 이름부터 주소·이름으로 잡는다 → [`RulePack::after_key`]로 시작을 칸 이름 뒤로 옮긴다
//!   (팩 `[name_filter] ner_key_strip`)
//! - 마스크 사각형을 정리할 때 값 앞의 글이 칸 이름인지 알아야 한다 → [`RulePack::key_start`]
//!   (팩 `[mask] joints`, crates/detect-seal/src/joint.rs)
//!
//! 칸 이름은 팩에 이미 적힌 목록(`[fields] keys`·`box_keys`, `[ink_phone] keys`)만 쓴다. 빈칸과 탭은 무시한다.

use crate::RulePack;
use pii_core::Label;

impl RulePack {
    /// 팩에 적힌 칸 이름 (빈칸과 끝의 쌍점을 뺀 글자, 두 글자 이상). `label`을 주면 그 라벨의 `[fields] keys`만
    fn key_forms(&self, label: Option<Label>) -> Vec<Vec<char>> {
        let form = |s: &str| -> Vec<char> {
            s.trim_end_matches([':', '：'])
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect()
        };
        let mut out: Vec<Vec<char>> = self
            .fields
            .keys
            .iter()
            .filter(|k| label.is_none_or(|l| k.label == l))
            .map(|k| form(&k.key))
            .collect();
        if label.is_none() {
            out.extend(self.fields.box_keys.iter().map(|k| form(&k.key)));
            if let Some(p) = &self.ink_phone {
                out.extend(p.keys.iter().map(|k| form(k)));
            }
        }
        out.retain(|k| k.len() >= 2);
        out
    }

    /// `pos` 앞의 글자를 가까운 것부터 `max`개 (빈칸·탭은 건너뛰고 줄바꿈에서 멈춤). (글자 위치, 글자)
    fn back(chars: &[char], pos: usize, max: usize) -> Vec<(usize, char)> {
        let mut out = Vec::new();
        for i in (0..pos.min(chars.len())).rev() {
            if chars[i] == '\n' || out.len() >= max {
                break;
            }
            if !chars[i].is_whitespace() {
                out.push((i, chars[i]));
            }
        }
        out
    }

    /// `pos` 바로 앞의 글이 칸 이름으로 끝나면 그 칸 이름의 첫 글자 위치 (가장 긴 칸 이름)
    pub fn key_start(&self, chars: &[char], pos: usize) -> Option<usize> {
        let keys = self.key_forms(None);
        let max = keys.iter().map(Vec::len).max()?;
        let before = Self::back(chars, pos, max);
        keys.iter()
            .filter(|k| before.len() >= k.len() && k.iter().rev().zip(&before).all(|(a, (_, b))| a == b))
            .map(|k| (k.len(), before[k.len() - 1].0))
            .max()
            .map(|(_, i)| i)
    }

    /// 탐지 `[start, end)`가 `label`의 칸 이름으로 시작하면 칸 이름 바로 뒤 위치, 아니면 `start`
    /// (팩 `ner_key_strip`이 꺼져 있으면 `start`).
    ///
    /// 칸 이름이 탐지 시작에 걸쳐 있어도 뗀다: "성\t명박은영"에서 탭 뒤 칸 "명박은영"만 남은 탐지. 이때는 앞 조각("성")이
    /// 칸에 혼자 있어야 한다 — "작성\t명재현"의 "명"은 성이다. 칸 이름을 떼고 두 글자 이상 남을 때만 뗀다
    pub fn after_key(&self, chars: &[char], start: usize, end: usize, label: Label) -> usize {
        let end = end.min(chars.len());
        if !self.name_filter.ner_key_strip || start >= end {
            return start;
        }
        let keys = self.key_forms(Some(label));
        let Some(max) = keys.iter().map(Vec::len).max() else {
            return start;
        };
        let before = Self::back(chars, start, max);
        let inside: Vec<(usize, char)> = (start..end)
            .filter(|&i| !chars[i].is_whitespace())
            .map(|i| (i, chars[i]))
            .collect();
        // (탐지 안에서 뗄 글자 수, 칸 이름 길이)가 가장 큰 것
        let mut best: Option<(usize, usize)> = None;
        for k in &keys {
            for out in 0..k.len() {
                let n = k.len() - out;
                if before.len() < out || inside.len() < n + 2 {
                    continue;
                }
                let head = k[..out].iter().rev().zip(&before).all(|(a, (_, b))| a == b);
                let tail = k[out..].iter().zip(&inside).all(|(a, (_, b))| a == b);
                // 앞 조각 앞에 글자가 더 있으면 다른 낱말의 끝이다
                let alone = out == 0
                    || before
                        .get(out)
                        .is_none_or(|(i, c)| !c.is_alphabetic() || chars[*i + 1..before[out - 1].0].contains(&'\t'));
                if head && tail && alone && best.is_none_or(|b| (n, k.len()) > b) {
                    best = Some((n, k.len()));
                }
            }
        }
        let Some((n, _)) = best else {
            return start;
        };
        let mut a = inside[n - 1].0 + 1;
        while a < end && (chars[a].is_whitespace() || chars[a] == ':' || chars[a] == '：') {
            a += 1;
        }
        a
    }
}
