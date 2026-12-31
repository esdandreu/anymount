/// A linked application's default public OneDrive client ID.
///
/// Submit at most one with `inventory::submit!`. Mount `client_id` overrides it.
#[derive(Debug)]
pub struct DefaultOneDriveClientId(pub &'static str);

inventory::collect!(DefaultOneDriveClientId);
