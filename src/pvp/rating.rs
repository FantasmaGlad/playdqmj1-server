pub const INITIAL_RATING: i32 = 1_000;
pub const MIN_RATING: i32 = 100;
pub const MAX_RATING: i32 = 4_000;
const K_FACTOR: i32 = 32;

pub(crate) fn displayed(rating: i32) -> i16 {
    i16::try_from(rating).unwrap_or(i16::MAX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RatingOutcome {
    pub p0_new: i32,
    pub p1_new: i32,
    pub p0_delta: i16,
    pub p1_delta: i16,
}

const EXPECTED_MILLIS: [(i32, i32); 17] = [
    (0, 500),
    (50, 571),
    (100, 640),
    (150, 703),
    (200, 760),
    (250, 808),
    (300, 849),
    (350, 882),
    (400, 909),
    (450, 930),
    (500, 947),
    (550, 960),
    (600, 969),
    (650, 977),
    (700, 983),
    (750, 987),
    (800, 990),
];

fn expected_score_millis(diff: i32) -> i32 {
    if diff < 0 {
        return 1_000 - expected_score_millis(diff.saturating_neg());
    }
    if diff >= 800 {
        return 990;
    }
    let idx = usize::try_from(diff / 50).unwrap_or(0);
    let rem = diff % 50;
    let (_, y0) = EXPECTED_MILLIS[idx];
    let (_, y1) = EXPECTED_MILLIS[(idx + 1).min(EXPECTED_MILLIS.len() - 1)];
    y0 + ((y1 - y0) * rem) / 50
}

pub fn compute_elo_update(r0: i32, r1: i32, winner_side: u8) -> RatingOutcome {
    let score0_millis = match winner_side {
        0 => 1_000,
        1 => 0,
        _ => 500,
    };
    let expected0 = expected_score_millis(r0.saturating_sub(r1));
    let numer = K_FACTOR * (score0_millis - expected0);
    let raw_delta0 = if numer >= 0 {
        (numer + 500) / 1_000
    } else {
        (numer - 500) / 1_000
    };
    let p0_new = r0.saturating_add(raw_delta0).clamp(MIN_RATING, MAX_RATING);
    let p1_new = r1.saturating_sub(raw_delta0).clamp(MIN_RATING, MAX_RATING);
    let p0_delta = i16::try_from(p0_new - r0).unwrap_or(0);
    let p1_delta = i16::try_from(p1_new - r1).unwrap_or(0);
    RatingOutcome {
        p0_new,
        p1_new,
        p0_delta,
        p1_delta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_rating_outcomes_are_symmetric() {
        let p0_wins = compute_elo_update(1_000, 1_000, 0);
        let p1_wins = compute_elo_update(1_000, 1_000, 1);
        assert_eq!((p0_wins.p0_delta, p0_wins.p1_delta), (16, -16));
        assert_eq!((p1_wins.p0_delta, p1_wins.p1_delta), (-16, 16));
        assert_eq!(p0_wins.p0_new, p1_wins.p1_new);
        assert_eq!(p0_wins.p1_new, p1_wins.p0_new);
    }

    #[test]
    fn asymmetric_ratings_swap_antisymmetrically() {
        for (r0, r1) in [(1_200, 950), (1_050, 1_025), (1_800, 1_000)] {
            let a = compute_elo_update(r0, r1, 0);
            let b = compute_elo_update(r1, r0, 1);
            assert_eq!(a.p0_delta, b.p1_delta);
            assert_eq!(a.p1_delta, b.p0_delta);
            let draw_a = compute_elo_update(r0, r1, 2);
            let draw_b = compute_elo_update(r1, r0, 2);
            assert_eq!(draw_a.p0_delta, draw_b.p1_delta);
            assert_eq!(draw_a.p1_delta, draw_b.p0_delta);
        }
    }
}
