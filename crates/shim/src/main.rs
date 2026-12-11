//! Console shim launcher (`gelato-shim.exe`).

fn main() -> std::process::ExitCode {
    gelato_shim::main(false)
}
