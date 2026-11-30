fn main() {
    if let Err(err) = hyperfurion_dictation::run() {
        eprintln!("hyperfurion-dictation: {err}");
        std::process::exit(1);
    }
}
