#![cfg(feature = "media")]

mod common;

use approvals::{Approver, ImageMeta, Modification, held};
use common::{Client, Reviewer};
use laravel::http::UploadedFile;
use laravel::http::client::Attachment;
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use laravel::validation::{Valid, Validate};

/// A 1x1 PNG.
fn png() -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==")
        .expect("valid base64")
}

async fn pending(client: &mut Client) -> laravel::Result<Modification> {
    Ok(held(update!(client { billing_address: "1 Main St" }).await)?.expect("held"))
}

#[laravel::test(app = common::create)]
async fn an_image_is_attached_to_a_pending_change(_app: Application) -> laravel::Result<()> {
    let _files = laravel::storage::fake("public")?;
    let mut client = create!(Client { name: "Acme" }).await?;
    let modification = pending(&mut client).await?;

    let meta = ImageMeta::new("front", "Front of the box").description("as received").index(2);
    let media =
        modification.add_image_bytes("Photo.PNG", png(), &meta).await.map_err(approvals::Error::into_laravel)?;

    assert_eq!(media.collection_name, "main");
    assert!(media.file_name.ends_with(".png"), "{}", media.file_name);
    assert_ne!(media.file_name, "Photo.PNG");
    assert_eq!(media.name, media.file_name.trim_end_matches(".png"));
    assert_eq!(media.order_column, 2);
    assert_eq!(media.get_custom_property("n"), Some(&serde_json::json!("front")));
    assert_eq!(media.get_custom_property("l"), Some(&serde_json::json!("Front of the box")));
    assert_eq!(media.get_custom_property("d"), Some(&serde_json::json!("as received")));
    assert_eq!(media.get_custom_property("h"), Some(&serde_json::Value::Null));

    assert_eq!(modification.images().await.map_err(approvals::Error::into_laravel)?.len(), 1);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn image_load_gives_the_name_the_label_and_a_url_per_size(_app: Application) -> laravel::Result<()> {
    let _files = laravel::storage::fake("public")?;
    let mut client = create!(Client { name: "Acme" }).await?;
    let modification = pending(&mut client).await?;
    let media = modification
        .add_image_bytes("photo.png", png(), &ImageMeta::new("front", "Front"))
        .await
        .map_err(approvals::Error::into_laravel)?;

    assert_eq!(Modification::image_load(None, &["thumb"]).await.map_err(approvals::Error::into_laravel)?, None);

    let loaded = Modification::image_load(Some(&media), &["thumb", "normal", "original"])
        .await
        .map_err(approvals::Error::into_laravel)?
        .expect("an image");

    // The conversions ran, so each size has a URL of its own.
    assert_ne!(loaded["thumb"], loaded["original"]);
    assert_ne!(loaded["normal"], loaded["thumb"]);
    assert_eq!(loaded["n"], "front");
    assert_eq!(loaded["l"], "Front");
    for size in ["thumb", "normal", "original"] {
        assert!(
            loaded[size].as_str().is_some_and(|url| url.contains(&media.file_name.trim_end_matches(".png").to_owned())),
            "{size}: {:?}",
            loaded[size]
        );
    }

    Ok(())
}

#[laravel::test(app = common::create)]
async fn deleting_a_modification_deletes_its_images(_app: Application) -> laravel::Result<()> {
    let _files = laravel::storage::fake("public")?;
    let mut client = create!(Client { name: "Acme" }).await?;
    let rita = create!(Reviewer { name: "Rita" }).await?;
    let modification = pending(&mut client).await?;
    modification
        .add_image_bytes("photo.png", png(), &ImageMeta::new("front", "Front"))
        .await
        .map_err(approvals::Error::into_laravel)?;

    let library = laravel::resolve::<approvals::medialibrary::MediaLibrary>().await?;
    let owner = approvals::medialibrary::HasMedia::media_owner(&modification).map_err(laravel::Error::from)?;
    assert_eq!(library.get_media(&owner, "main").await.map_err(laravel::Error::from)?.len(), 1);

    modification.clone().delete().await?;

    assert_eq!(library.get_media(&owner, "main").await.map_err(laravel::Error::from)?.len(), 0);
    assert!(!rita.approve(&modification, None).await?.is_accepted(), "a deleted change cannot be approved");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_file_of_any_type_is_attached(_app: Application) -> laravel::Result<()> {
    let _files = laravel::storage::fake("public")?;
    let mut client = create!(Client { name: "Acme" }).await?;
    let modification = pending(&mut client).await?;
    let meta = ImageMeta::new("file", "File");

    let files: [(&str, &[u8]); 7] = [
        ("contract.pdf", b"%PDF-1.7\n%%EOF\n"),
        ("archive.zip", b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"),
        ("notes.txt", b"plain text"),
        ("drawing.svg", br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#),
        ("page.html", b"<!DOCTYPE html><p>hi</p>"),
        ("data.bin", &[0, 159, 146, 150]),
        ("no_extension", b"anything"),
    ];

    for (name, content) in files {
        let media = modification
            .add_image_bytes(name, content.to_vec(), &meta)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        // With no conversion to point to, every size is the file itself.
        let loaded = Modification::image_load(Some(&media), &["thumb", "original"])
            .await
            .map_err(approvals::Error::into_laravel)?
            .expect("a file");
        assert_eq!(loaded["thumb"], loaded["original"], "{name}");
    }

    assert_eq!(modification.images().await.map_err(approvals::Error::into_laravel)?.len(), files.len());

    Ok(())
}

#[derive(serde::Deserialize, Validate)]
#[validate(anyone)]
struct Upload {
    #[validate(required, max_kilobytes = 64)]
    file: UploadedFile,
}

/// What an application's controller does: validate, then attach.
async fn upload(Valid(form): Valid<Upload>) -> laravel::Result<String> {
    let modification = Modification::query().first().await?.expect("a pending change");
    let media = modification
        .add_image(&form.file, &ImageMeta::new("front", "Front"))
        .await
        .map_err(approvals::Error::into_laravel)?;

    Ok(media.file_name)
}

fn with_upload_route() -> Application {
    common::configure_with(|builder| builder, true)
        .with_routing(|routing, _config| {
            routing.api(|router| {
                router.post("/upload", upload);
            });
        })
        .create()
}

#[laravel::test(app = with_upload_route)]
async fn an_upload_of_a_request_is_attached(app: Application) -> laravel::Result<()> {
    let _files = laravel::storage::fake("public")?;
    let mut client = create!(Client { name: "Acme" }).await?;
    let modification = pending(&mut client).await?;

    app.post("/api/upload").attach("file", Attachment::from_data(png(), "Photo.PNG")).await.assert_ok();

    let images = modification.images().await.map_err(approvals::Error::into_laravel)?;
    assert_eq!(images.len(), 1);
    assert!(images[0].file_name.ends_with(".png"), "{}", images[0].file_name);
    assert_eq!(images[0].size, png().len() as u64);

    Ok(())
}
