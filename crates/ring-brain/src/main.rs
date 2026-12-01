//! `ring`: the command line for Ring's brain. Everything lives in the library.

use ring_brain::cli::{run, Env};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let stdin = std::io::stdin();
    let code = run(
        &args,
        &Env::from_process(),
        &mut stdin.lock(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    std::process::exit(code);
}
