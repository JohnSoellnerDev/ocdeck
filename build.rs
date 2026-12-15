// The UI is embedded into the program. When its build changes, the program must be compiled again.
fn main() {
    println!("cargo:rerun-if-changed=ui/dist");
}
