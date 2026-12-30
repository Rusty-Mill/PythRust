//! Python slice normalization over code-point or element positions.
//! Wider arithmetic is internal: even the final unused increment is safe.

#[derive(Clone, Debug)]
pub struct Indices {
    next: i128,
    stop: i128,
    step: i128,
}

pub fn indices(len: usize, start: Option<i64>, stop: Option<i64>, step: i64) -> Option<Indices> {
    if step == 0 {
        return None;
    }
    let n = len as i128;
    let backwards = step < 0;
    let low = if backwards { -1 } else { 0 };
    let high = if backwards { n - 1 } else { n };
    let bound = |v: i64| {
        let v = i128::from(v);
        let v = if v < 0 { v + n } else { v };
        v.clamp(low, high)
    };
    Some(Indices {
        next: start
            .map(bound)
            .unwrap_or(if backwards { n - 1 } else { 0 }),
        stop: stop.map(bound).unwrap_or(if backwards { -1 } else { n }),
        step: i128::from(step),
    })
}

impl Indices {
    /// How many positions are left.
    fn left(&self) -> usize {
        let (gap, step) = match self.step < 0 {
            true => (self.next - self.stop, -self.step),
            false => (self.stop - self.next, self.step),
        };
        match gap > 0 {
            // Both lie within `[-1, len]`, so the count fits.
            true => ((gap + step - 1) / step) as usize,
            false => 0,
        }
    }
}

/// The count is exact, so a collected slice is allocated once.
impl ExactSizeIterator for Indices {}

impl Iterator for Indices {
    type Item = usize;

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left(), Some(self.left()))
    }

    fn next(&mut self) -> Option<usize> {
        let active = if self.step < 0 {
            self.next > self.stop
        } else {
            self.next < self.stop
        };
        if !active {
            return None;
        }
        let at = self.next as usize; // normalized into [0, len)
        self.next += self.step;
        Some(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_stop_and_extremes() {
        let collect = |n, a, b, c| indices(n, a, b, c).unwrap().collect::<Vec<_>>();
        assert_eq!(collect(5, None, None, -1), [4, 3, 2, 1, 0]);
        assert!(collect(5, None, Some(-1), -1).is_empty());
        assert!(collect(0, None, None, i64::MIN).is_empty());
        assert_eq!(
            collect(5, Some(i64::MIN), Some(i64::MAX), 1),
            [0, 1, 2, 3, 4]
        );
        assert_eq!(collect(5, None, None, i64::MIN), [4]);
        assert_eq!(collect(5, None, None, i64::MAX), [0]);
        assert!(indices(5, None, None, 0).is_none());
    }

    #[test]
    fn the_count_left_matches_what_is_yielded() {
        let bounds = [
            None,
            Some(-9),
            Some(-2),
            Some(0),
            Some(1),
            Some(3),
            Some(5),
            Some(9),
        ];
        for len in [0, 1, 5] {
            for (start, stop) in bounds
                .iter()
                .flat_map(|a| bounds.iter().map(move |b| (*a, *b)))
            {
                for step in [1, 2, 3, 7, -1, -2, -7, i64::MAX, i64::MIN] {
                    let mut all = indices(len, start, stop, step).unwrap();
                    let yielded: Vec<usize> = all.clone().collect();
                    assert_eq!(all.size_hint(), (yielded.len(), Some(yielded.len())));
                    assert_eq!(all.len(), yielded.len());
                    all.next();
                    let rest = yielded.len().saturating_sub(1);
                    assert_eq!(all.size_hint(), (rest, Some(rest)));
                }
            }
        }
    }
}
