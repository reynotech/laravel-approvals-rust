//! Images attached to a pending change (`HasModificationMedia`), on top of spatie-laravel-medialibrary.
//!
//! [`Modification`] is a [`HasMedia`] owner with one collection, `main`, and two conversions, `thumb` (300x200) and
//! `normal` (800x600), both fitted inside the size. Register the library's provider next to this one:
//!
//! ```ignore
//! providers.add(approvals::ApprovalsBuilder::new().model::<Client>().provider());
//! providers.add(approvals::medialibrary::service_provider());
//! ```
//!
//! Deleting a modification deletes its images when the library is registered.

use laravel::http::UploadedFile;
use serde_json::{Map, Value as Json, json};
use spatie_medialibrary::{Collection, Conversion, Fit, HasMedia, Media, MediaLibrary};

use crate::Result;
use crate::models::Modification;

/// The collection images are added to.
pub const COLLECTION: &str = "main";

/// What the PHP array `$meta` carried, with its aliases (`n` or `name`, `l` or `label`, `d` or `description`, `h` or
/// `helpText`, `i`, `imageIndex` or `index`) as plain fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageMeta {
    /// Short name of the image (`n`). Required.
    pub name: String,
    /// What to call it on screen (`l`). Required.
    pub label: String,
    /// Longer text (`d`).
    pub description: Option<String>,
    /// Hint shown with the field (`h`).
    pub help_text: Option<String>,
    /// Position among the images of the change (`i`).
    pub index: i64,
}

impl ImageMeta {
    /// The two required values.
    #[must_use]
    pub fn new(name: impl Into<String>, label: impl Into<String>) -> Self {
        Self { name: name.into(), label: label.into(), ..Self::default() }
    }

    /// Set the description.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Set the help text.
    #[must_use]
    pub fn help_text(mut self, help_text: impl Into<String>) -> Self {
        self.help_text = Some(help_text.into());
        self
    }

    /// Set the position.
    #[must_use]
    pub const fn index(mut self, index: i64) -> Self {
        self.index = index;
        self
    }

    fn properties(&self) -> Json {
        json!({"n": self.name, "l": self.label, "d": self.description, "h": self.help_text})
    }
}

impl HasMedia for Modification {
    fn media_collections(&self) -> Vec<Collection> {
        vec![Collection::new(COLLECTION)]
    }

    fn media_conversions(&self, _media: Option<&Media>) -> Vec<Conversion> {
        vec![
            Conversion::new("thumb").fit(Fit::Contain, 300, 200),
            Conversion::new("normal").fit(Fit::Contain, 800, 600),
        ]
    }
}

/// A name like the one Laravel's `UploadedFile::hashName` gives: random, with the extension of the original.
fn hash_name(client_name: &str) -> String {
    let stem = uuid::Uuid::new_v4().simple().to_string();

    match client_name.rsplit_once('.') {
        Some((_, extension)) if !extension.is_empty() => format!("{stem}.{}", extension.to_ascii_lowercase()),
        _ => stem,
    }
}

async fn library_for(modification: &Modification) -> Result<MediaLibrary> {
    // Conversions are registered per owner, so the library that adds the image has to know this one.
    let mut library = (*laravel::resolve::<MediaLibrary>().await?).clone();
    library.register_model(modification)?;

    Ok(library)
}

impl Modification {
    /// Attach an uploaded file to the `main` collection (`addImage`). It may be of any type, not only an image.
    ///
    /// Validate the upload before calling this, as in any Laravel application: no type is filtered here. The file keeps its
    /// extension on the disk.
    ///
    /// The file is stored under a random name that keeps its extension, and `meta` goes to the media's custom properties as
    /// `n`, `l`, `d` and `h`.
    ///
    /// # Errors
    ///
    /// The media library's errors: a file that is too big or has an extension the library blocks, an unreadable upload, a
    /// failed write.
    pub async fn add_image(&self, upload: &UploadedFile, meta: &ImageMeta) -> Result<Media> {
        let owner = self.media_owner()?;
        let library = library_for(self).await?;
        let name = hash_name(upload.client_name());

        Ok(attach(library.add_media_from_upload(&owner, upload)?, &name, meta)
            .to_media_collection(COLLECTION, None)
            .await?)
    }

    /// [`add_image`](Self::add_image) for bytes already in memory, such as a file read from another disk.
    ///
    /// # Errors
    ///
    /// The media library's errors.
    pub async fn add_image_bytes(
        &self,
        file_name: &str,
        bytes: impl Into<Vec<u8>> + Send,
        meta: &ImageMeta,
    ) -> Result<Media> {
        let owner = self.media_owner()?;
        let library = library_for(self).await?;
        let name = hash_name(file_name);

        Ok(attach(library.add_media_from_bytes(&owner, file_name, bytes), &name, meta)
            .to_media_collection(COLLECTION, None)
            .await?)
    }

    /// The images of this change, in order.
    ///
    /// # Errors
    ///
    /// The media library's errors.
    pub async fn images(&self) -> Result<Vec<Media>> {
        let library = laravel::resolve::<MediaLibrary>().await?;

        Ok(library.get_media(&self.media_owner()?, COLLECTION).await?)
    }

    /// The name, the label and the URL of each requested size of an image (`imageLoad`).
    ///
    /// `loads` are any of `thumb`, `normal` and `original`; a size whose conversion has not been generated yet gives the URL
    /// of the original. `None` when there is no image.
    ///
    /// # Errors
    ///
    /// The media library's errors, such as a disk that cannot make a URL.
    pub async fn image_load(media: Option<&Media>, loads: &[&str]) -> Result<Option<Map<String, Json>>> {
        let Some(media) = media else { return Ok(None) };
        let library = laravel::resolve::<MediaLibrary>().await?;

        let mut profile = Map::new();
        profile.insert("n".into(), media.get_custom_property("n").cloned().unwrap_or(Json::Null));
        profile.insert("l".into(), media.get_custom_property("l").cloned().unwrap_or(Json::Null));

        for load in loads {
            let conversion = if *load == "original" { "" } else { load };
            // `get_url` of a conversion that was not generated is the original's, as `hasGeneratedConversion` decides in PHP.
            let url = if conversion.is_empty() || media.has_generated_conversion(conversion) {
                library.get_url(media, conversion).await?
            } else {
                library.get_url(media, "").await?
            };
            profile.insert((*load).to_owned(), Json::String(url));
        }

        Ok(Some(profile))
    }
}

fn attach<'a>(
    adder: spatie_medialibrary::FileAdder<'a>,
    hash: &str,
    meta: &ImageMeta,
) -> spatie_medialibrary::FileAdder<'a> {
    let stem = hash.split('.').next().unwrap_or(hash);

    adder.with_custom_properties(meta.properties()).set_order(meta.index).using_name(stem).using_file_name(hash)
}
