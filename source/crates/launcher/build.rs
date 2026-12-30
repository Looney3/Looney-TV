fn main() {
    slint_build::compile("ui/app.slint").unwrap();
    // Android only: the helper-event receiver (java/) as a dex the launcher loads at runtime (no Java in the APK);
    // min API 25 = a dex version the Fire TV Stick (Android 7.1) can load too
    if !std::env::var("TARGET").unwrap().contains("android") { return; }
    use android_build::{Dexer, JavaBuild};
    let out: std::path::PathBuf = std::env::var_os("OUT_DIR").unwrap().into();
    let classes = out.join("java");
    let _ = std::fs::remove_dir_all(&classes);
    std::fs::create_dir_all(&classes).unwrap();
    let jar = android_build::android_jar(None).expect("no Android platform");
    let srcs = ["java/tv/looney/launcher/Events.java", "java/tv/looney/launcher/Bt.java"];
    let o = JavaBuild::new().files(srcs).class_path(&jar).classes_out_dir(&classes).java_source_version(8).java_target_version(8)
        .command().unwrap().output().unwrap();
    assert!(o.status.success(), "javac: {}", String::from_utf8_lossy(&o.stderr));
    let o = Dexer::new().android_jar(&jar).class_path(&classes).collect_classes(&classes).unwrap().release(true)
        .android_min_api(25).out_dir(out).command().unwrap().output().unwrap();
    assert!(o.status.success(), "d8: {}", String::from_utf8_lossy(&o.stderr));
    for src in srcs { println!("cargo:rerun-if-changed={src}"); }
}
