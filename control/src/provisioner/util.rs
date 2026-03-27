use rand::distr::{Alphanumeric, SampleString};

/// Generate a string of `count` random alphanumeric characters.
pub fn generate_random_string(count: usize) -> String {
    Alphanumeric.sample_string(&mut rand::rng(), count)
}
