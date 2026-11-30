//! macn-play command-line entry (MACN-cheese / WINN / LINCE).
fn main() {
    std::process::exit(macn_play::run_argv(std::env::args().skip(1).collect()));
}
