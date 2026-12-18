#[path = "../native-build.rs"]
mod native_build;

fn main() {
    native_build::compile_resource("QuietShift 控制面板");
    slint_build::compile("ui/app.slint").unwrap();
}
