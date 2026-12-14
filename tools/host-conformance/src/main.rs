use std::{env, fs};
use veyrix_plugin_catalog::{CatalogChannel, VerifiedCatalog};
use veyrix_plugin_package::{TrustKey, VerifiedPackage, decode_hex};

fn main() {
    let mut args = env::args().skip(1);
    let payload_path = args.next().expect("payload path");
    let signature_path = args.next().expect("signature path");
    let package_path = args.next().expect("package path");
    let now = args.next().expect("unix seconds").parse().expect("unix seconds");
    let key_id = args.next().expect("key id");
    let channel = match args.next().expect("channel").as_str() {
        "stable" => CatalogChannel::Stable,
        "beta" => CatalogChannel::Beta,
        _ => panic!("channel"),
    };
    let coordinates = env::var("VEYRIX_CATALOG_TEST_COORDINATES")
        .ok()
        .and_then(|value| decode_hex::<64>(&value))
        .expect("coordinates");
    let payload = fs::read(payload_path).expect("read payload");
    let signature = fs::read(signature_path).expect("read signature");
    let package_bytes = fs::read(package_path).expect("read package");
    let keys = [TrustKey {
        id: &key_id,
        coordinates,
    }];
    let catalog = VerifiedCatalog::open_detached(
        &payload,
        &signature,
        &keys,
        None,
        channel,
        now,
    )
    .expect("detached catalog verification");
    let package = VerifiedPackage::verify(&package_bytes, &keys).expect("package verification");
    catalog
        .validate_manifest(&package.manifest().id, package.manifest())
        .expect("catalog and package manifest metadata");
    let checkpoint = catalog.checkpoint();
    print!(
        "{} {} {} package-verified manifest-match files={}",
        catalog.channel(),
        catalog.sequence(),
        checkpoint
            .payload_digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
        package.files().count()
    );
}
