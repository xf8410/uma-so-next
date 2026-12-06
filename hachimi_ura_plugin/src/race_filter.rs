//! Pure selection policy. Caller supplies the CURRENT turn's enterable programs and
//! the CURRENT runner's effective aptitudes (or explicitly identified MDB fallback).
//! Keep the picked instance_id through registration; a grade alone is ambiguous.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DistanceType { Short, Mile, Middle, Long }

pub fn distance_type(meters: i32) -> DistanceType {
    match meters {
        ..=1400 => DistanceType::Short,
        1401..=1800 => DistanceType::Mile,
        1801..=2400 => DistanceType::Middle,
        _ => DistanceType::Long,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ground { Turf, Dirt, Unknown }

pub fn ground_from_code(code: i32) -> Ground {
    match code { 1 => Ground::Turf, 2 => Ground::Dirt, _ => Ground::Unknown }
}

/// Raw card_rarity_data encoding: G=1 ... S=8. Unknown is not S.
pub type GradeScore = i32;
#[derive(Clone, Copy, Debug)]
pub struct Aptitude {
    pub dist: [GradeScore; 4],
    pub ground: [GradeScore; 2],
    pub style: [GradeScore; 4],
    pub running_style: usize,
    pub is_filly: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct RaceCandidate {
    pub instance_id: i32,
    pub month: i32,
    pub half: i32,
    pub need_fan: i32,
    pub filly_only: bool,
    pub grade: i32,
    pub distance: i32,
    pub ground: Ground,
    pub is_target: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct FilterConfig { pub require_fan: bool }
impl Default for FilterConfig {
    fn default() -> Self { Self { require_fan: true } }
}

/// matsuri preset representation (1=G1 ... 4=OP); MDB grade 0 is NOT G1.
pub fn preset_grade(grade: i32) -> Option<u8> {
    match grade { 100 => Some(1), 200 => Some(2), 300 => Some(3), 400 => Some(4), _ => None }
}

fn fits(apt: &Aptitude, race: &RaceCandidate) -> Option<(i32, i32)> {
    if race.distance <= 0 { return None; }
    let d = apt.dist[distance_type(race.distance) as usize];
    let g = match race.ground {
        Ground::Turf => apt.ground[0], Ground::Dirt => apt.ground[1], Ground::Unknown => return None,
    };
    ((5..=8).contains(&d) && (4..=8).contains(&g)).then_some((d, g))
}

pub fn eligible(apt: &Aptitude, race: &RaceCandidate, fan: i32, cfg: &FilterConfig) -> bool {
    race.is_target || (race.instance_id > 0 && preset_grade(race.grade).is_some()
        && (!cfg.require_fan || fan >= race.need_fan)
        && (!race.filly_only || apt.is_filly) && fits(apt, race).is_some())
}

/// Candidate ranking only, not a training-action weight or win probability.
/// Grade dominates, then distance aptitude, then surface. Stable tie by input order.
pub fn score(apt: &Aptitude, race: &RaceCandidate, _fan: i32) -> f64 {
    if race.is_target { return f64::INFINITY; }
    match (preset_grade(race.grade), fits(apt, race)) {
        (Some(grade), Some((d, g))) => f64::from(5 - grade) * 100.0 + f64::from(d * 10 + g),
        _ => f64::NEG_INFINITY,
    }
}

pub fn pick(apt: &Aptitude, races: &[RaceCandidate], fan: i32, cfg: &FilterConfig) -> Option<usize> {
    let mut best = None;
    let mut best_score = f64::NEG_INFINITY;
    for (i, r) in races.iter().enumerate() {
        if !eligible(apt, r, fan, cfg) { continue; }
        let s = score(apt, r, fan);
        if s > best_score { best = Some(i); best_score = s; }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    fn runner() -> Aptitude { Aptitude { dist: [1,5,7,7], ground: [4,7], style: [1;4], running_style: 0, is_filly: false } }
    fn race(id: i32, grade: i32, distance: i32, ground: Ground) -> RaceCandidate {
        RaceCandidate { instance_id: id, month: 1, half: 1, need_fan: 0, filly_only: false, grade, distance, ground, is_target: false }
    }
    #[test] fn short_g_dirt_a_loses_to_mile_c_turf_d_op() {
        let races = [race(1,100,1200,Ground::Dirt),race(2,400,1600,Ground::Turf)];
        assert_eq!(pick(&runner(),&races[..1],0,&FilterConfig::default()),None);
        assert_eq!(pick(&runner(),&races,0,&FilterConfig::default()),Some(1));
    }
    #[test] fn thresholds_and_invalid_values() {
        let r = race(3,100,1800,Ground::Turf);
        for d in 0..=9 { for g in 0..=9 {
            let mut a=runner(); a.dist[1]=d; a.ground[0]=g;
            assert_eq!(eligible(&a,&r,0,&FilterConfig::default()), (5..=8).contains(&d) && (4..=8).contains(&g));
        }}
        for bad in [race(1,0,1200,Ground::Turf),race(1,100,1600,Ground::Unknown),race(1,100,0,Ground::Turf)] {
            assert!(!eligible(&runner(),&bad,0,&FilterConfig::default()));
        }
    }
    #[test] fn fan_filly_and_mandatory() {
        let mut r=race(1,200,2000,Ground::Turf); r.need_fan=500;
        assert!(!eligible(&runner(),&r,499,&FilterConfig::default()));
        assert!(eligible(&runner(),&r,500,&FilterConfig::default()));
        r.filly_only=true; assert!(!eligible(&runner(),&r,500,&FilterConfig::default()));
        r.is_target=true; assert!(eligible(&runner(),&r,0,&FilterConfig::default()));
    }
}