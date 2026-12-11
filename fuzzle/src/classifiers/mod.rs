pub mod moderation;
pub mod tag_model;
pub mod trust;

const GATE_MARGIN: f64 = 1.0;

pub fn worse(new: Option<f64>, old: Option<f64>) -> bool {
    old.is_some_and(|old| new.is_none_or(|new| new < old - GATE_MARGIN))
}
