/// Registers a linked application's default public OneDrive client ID.
///
/// Register at most one default. Mount settings can override it with
/// `client_id`.
///
/// # Examples
///
/// ```
/// use anymount::DefaultOneDriveClientId;
/// # use anymount::domain::StorageConfig;
///
/// inventory::submit! {
///     DefaultOneDriveClientId("00000000-0000-0000-0000-000000000001")
/// }
/// # let config: Box<dyn StorageConfig> =
/// #     serde_json::from_str(r#"{"type":"onedrive"}"#).unwrap();
/// # let connector = config.create_connector("drive".into()).unwrap();
/// # let redirect = connector.authorization().unwrap().redirect().unwrap();
/// # let start = futures::executor::block_on(
/// #     redirect.begin_redirect("https://example.com/callback"),
/// # ).unwrap();
/// # assert!(start.authorization_url
/// #     .contains("client_id=00000000-0000-0000-0000-000000000001"));
/// ```
#[derive(Debug)]
pub struct DefaultOneDriveClientId(pub &'static str);

inventory::collect!(DefaultOneDriveClientId);
