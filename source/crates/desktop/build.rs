fn main() {
    // the exe's icon (taskbar, Start menu, Alt+Tab)
    #[cfg(windows)]
    embed_resource::compile("res/looneytv.rc", embed_resource::NONE).manifest_optional().unwrap();
}
