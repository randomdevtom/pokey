fn main() {
    let fake_friend = std::env::args().skip(1).any(|arg| arg == "--fake-friend");

    println!("pokey {}", env!("CARGO_PKG_VERSION"));
    if fake_friend {
        println!("fake friend mode: not implemented yet");
    }
}
