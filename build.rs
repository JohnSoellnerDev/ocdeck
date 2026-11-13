// Die Oberfläche wird in das Programm eingebettet. Ändert sich ihr Build, muss neu kompiliert werden.
fn main() {
    println!("cargo:rerun-if-changed=ui/dist");
}
