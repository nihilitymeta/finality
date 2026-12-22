//! Disabled standalone worker. No production isolation boundary exists yet.
//!
//! Deliberately consume no input and execute no player code, even when launched
//! directly or with attacker-controlled arguments or environment.
fn main() {
    std::process::exit(1);
}
