//! What Android loads and starts; all of the app is in `nadavoria`.
#![cfg(target_os = "android")]

#[unsafe(no_mangle)]
fn android_main(android: slint::android::AndroidApp) {
    let files = android.internal_data_path().expect("an app has a folder of its own");
    slint::android::init(android).expect("the window system");
    app::app::phone(files);
}
