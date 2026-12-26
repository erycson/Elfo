fn main() {
    // The guest's syscalls run on the Windows stack of each thread, the main one included. A part
    // twice as large as the deepest of them is committed when the thread is made: a stack that has
    // to grow when there is nothing left to commit ends the process, and a thread that cannot be
    // made is only an error.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:8388608,262144");

        // Loaded on first use: every DLL in the process is copied at each guest `fork` and torn
        // down at each exit, and the guest uses none of these unless it asks for what they do.
        // Not `ws2_32`: Winsock first loaded in a forked child does not work fully.
        for dll in [
            "winhttp", "userenv", "iphlpapi", "combase", "psapi", "advapi32", "bcrypt", "user32",
            "gdi32", "ole32", "shell32", "dnsapi",
        ] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}.dll");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
