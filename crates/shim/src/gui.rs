//! GUI-subsystem shim launcher (`gelato-shim-gui.exe`): avoids opening a console window
//! without patching the console launcher's PE header at runtime.
#![windows_subsystem = "windows"]

fn main() -> std::process::ExitCode {
    gelato_shim::main(true)
}
