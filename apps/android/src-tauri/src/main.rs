// Android loads the library directly through the entry point in lib.rs, so
// this binary exists only so the crate can also be built and run on the host
// for a quick check without an emulator in the way.
fn main() {
    kitbox_lib::run()
}
