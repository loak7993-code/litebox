//! Shared helpers for the integration tests: locate the toolchain-built smoke
//! APK without hardcoding a machine-specific path.

use std::path::PathBuf;

/// Find the smoke APK: `LITEBOX_SMOKE_APK` wins, then the repo-relative
/// `examples/smoke/build/smoke.apk`. Returns `None` (with a clear message) when
/// the APK has not been built yet, unless `LITEBOX_REQUIRE_SMOKE_APK=1` is set,
/// in which case the test fails loudly (used by CI so skips cannot hide).
pub fn smoke_apk() -> Option<PathBuf> {
    let candidates = [
        std::env::var_os("LITEBOX_SMOKE_APK").map(PathBuf::from),
        Some(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/smoke/build/smoke.apk"),
        ),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let msg = "smoke APK not found: build it with examples/smoke/build.sh \
               (or set LITEBOX_SMOKE_APK to an existing smoke.apk)";
    if std::env::var("LITEBOX_REQUIRE_SMOKE_APK").as_deref() == Ok("1") {
        panic!("{msg}");
    }
    eprintln!("SKIP: {msg}");
    None
}
