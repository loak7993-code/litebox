//! Debug utility: dump manifest facts from an APK.
use std::error::Error;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(apk_path) = args.get(1) else {
        eprintln!("usage: apkinfo <apk>");
        std::process::exit(2);
    };
    if let Err(e) = dump(apk_path) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn dump(apk_path: &str) -> Result<(), Box<dyn Error>> {
    let bytes = std::fs::read(apk_path)?;
    let ar = litebox_zip::ZipArchive::open(&bytes)?;
    let axml = ar.read("AndroidManifest.xml")?;
    match litebox_android::axml::parse_manifest(&axml) {
        Ok(m) => {
            println!("package: {}", m.package);
            println!("version: {:?}", m.version_name);
            println!("label: {:?}", m.label);
            println!("launcher: {:?}", m.launcher_activity);
            println!("activities: {:?}", m.activities);
        }
        Err(e) => println!("error: {e}"),
    }
    Ok(())
}
