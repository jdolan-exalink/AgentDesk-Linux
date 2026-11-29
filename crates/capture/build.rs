fn main() {
    println!("cargo:rerun-if-changed=c/h264_ffmpeg.c");
    println!("cargo:rerun-if-changed=c/pipewire_capture.c");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }

    let avcodec = pkg_config::Config::new()
        .probe("libavcodec")
        .expect("libavcodec (ffmpeg-dev) es requerido en Linux");
    let avutil = pkg_config::Config::new()
        .probe("libavutil")
        .expect("libavutil (ffmpeg-dev) es requerido en Linux");
    let _pulse = pkg_config::Config::new()
        .probe("libpulse-simple")
        .expect("libpulse-simple (pulse/pipewire dev) es requerido en Linux");
    let pipewire = pkg_config::Config::new()
        .probe("libpipewire-0.3")
        .expect("libpipewire-0.3 (pipewire-dev) es requerido en Linux");

    let mut h264_build = cc::Build::new();
    h264_build.file("c/h264_ffmpeg.c").opt_level(2);
    for inc in avcodec.include_paths.iter().chain(avutil.include_paths.iter()) {
        h264_build.include(inc);
    }
    h264_build.compile("ad_h264_ffmpeg");

    let mut pw_build = cc::Build::new();
    pw_build.file("c/pipewire_capture.c").opt_level(2);
    for inc in &pipewire.include_paths {
        pw_build.include(inc);
    }
    pw_build.compile("ad_pipewire_capture");
}
