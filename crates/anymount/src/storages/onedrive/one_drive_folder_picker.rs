use super::{
    GRAPH_ENDPOINT, OneDriveAccess, OneDriveConfig, OneDriveConnector,
    drive_item_url, one_drive_connector::runtime, valid_item_id,
};
use crate::domain::{
    Authorization, AuthorizationError, FolderPicker, FolderSelection,
    StorageFolder,
};
use oauth2::http::{
    HeaderValue, Method, Request, StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

/// Browses a work or school OneDrive and grants an app access to a folder.
#[derive(Debug)]
pub struct OneDriveFolderPicker {
    connector: OneDriveConnector,
    mount_config: OneDriveConfig,
    mount_client_id: String,
}

impl OneDriveFolderPicker {
    /// Creates a picker with separate setup and runtime app registrations.
    ///
    /// # Errors
    ///
    /// Rejects unsupported endpoints, missing or matching client IDs, and
    /// failure to initialize the authorization runtime.
    pub fn new(
        mut mount_config: OneDriveConfig,
        identity: String,
        compiled_default: Option<&'static str>,
    ) -> Result<Self, AuthorizationError> {
        mount_config.validate_endpoint()?;
        let setup_client_id = mount_config
            .setup_client_id
            .take()
            .ok_or(AuthorizationError::Setup)?;
        let setup_client_id = setup_client_id.trim();
        let mount_client_id = mount_config
            .resolve_client_id(compiled_default)
            .map_err(|_| AuthorizationError::Setup)?
            .trim();
        if setup_client_id.is_empty()
            || setup_client_id.eq_ignore_ascii_case(mount_client_id)
        {
            return Err(AuthorizationError::Setup);
        }
        let mount_client_id = mount_client_id.to_ascii_lowercase();
        mount_config.access_token = None;
        mount_config.refresh_token = None;
        mount_config.expires_at = None;
        mount_config.scopes = None;
        mount_config.binding = None;
        mount_config.credential_generation = 0;

        let identity =
            format!("{}:{mount_client_id}{identity}", mount_client_id.len());
        Ok(Self {
            connector: OneDriveConnector::for_folder_setup(
                setup_client_id,
                identity,
            )?,
            mount_config,
            mount_client_id,
        })
    }

    async fn request(
        &self,
        method: Method,
        url: &str,
        body: Option<Value>,
        expected: StatusCode,
    ) -> Result<oauth2::HttpResponse, AuthorizationError> {
        let credential = self.connector.request_credentials(None).await?;
        let mut bearer =
            HeaderValue::from_str(&format!("Bearer {}", credential.token,))
                .map_err(|_| AuthorizationError::Setup)?;
        bearer.set_sensitive(true);
        let mut request = Request::builder()
            .uri(url)
            .method(method)
            .header(AUTHORIZATION, bearer);
        let body = if let Some(body) = body {
            request = request.header(CONTENT_TYPE, "application/json");
            body.to_string().into_bytes()
        } else {
            Vec::new()
        };
        let request =
            request.body(body).map_err(|_| AuthorizationError::Setup)?;
        let response = runtime(&self.connector).request(request).await?;
        let status = response.status();
        if status == expected {
            return Ok(response);
        }
        Err(match status {
            StatusCode::UNAUTHORIZED => {
                self.connector.reject_credentials(credential.generation);
                AuthorizationError::SignInRequired
            }
            StatusCode::FORBIDDEN => AuthorizationError::PermissionDenied,
            StatusCode::TOO_MANY_REQUESTS => AuthorizationError::Temporary,
            _ if status.is_server_error() => AuthorizationError::Temporary,
            _ => AuthorizationError::Setup,
        })
    }
}

#[async_trait::async_trait(?Send)]
impl FolderPicker for OneDriveFolderPicker {
    fn authorization(&self) -> Option<&dyn Authorization> {
        Some(&self.connector)
    }

    async fn list(
        &self,
        parent: Option<&str>,
    ) -> Result<Vec<StorageFolder>, AuthorizationError> {
        let mut url = item_url(
            parent,
            "/children?$select=id,name,folder,parentReference",
        )?;
        let mut visited = HashSet::new();
        let mut folders = Vec::new();
        loop {
            let response = self
                .request(Method::GET, &url, None, StatusCode::OK)
                .await?;
            let page: GraphChildren = decode(&response)?;
            for item in
                page.value.into_iter().filter(|item| item.folder.is_some())
            {
                folders.push(item.into_folder()?);
            }
            let Some(next) = page.next_link else {
                return Ok(folders);
            };
            let next = next_url(&next)?;
            visited.insert(url);
            if visited.contains(&next) {
                return Err(AuthorizationError::Setup);
            }
            url = next;
        }
    }

    async fn create(
        &self,
        parent: Option<&str>,
        name: &str,
    ) -> Result<StorageFolder, AuthorizationError> {
        if name.trim().is_empty() {
            return Err(AuthorizationError::Setup);
        }
        let url = item_url(parent, "/children")?;
        let response = self
            .request(
                Method::POST,
                &url,
                Some(json!({
                    "name": name,
                    "folder": {},
                    "@microsoft.graph.conflictBehavior": "fail",
                })),
                StatusCode::CREATED,
            )
            .await?;
        let item: GraphItem = decode(&response)?;
        if item.folder.is_none() {
            return Err(AuthorizationError::Setup);
        }
        item.into_folder()
    }

    async fn select(
        &self,
        folder_id: &str,
        writable: bool,
    ) -> Result<FolderSelection, AuthorizationError> {
        let (drive_id, item_id) = parse_folder_id(folder_id)?;
        let item = drive_item_url(GRAPH_ENDPOINT, &drive_id, &item_id, "");
        let response = self
            .request(
                Method::GET,
                &format!("{item}?$select=folder,root"),
                None,
                StatusCode::OK,
            )
            .await?;
        let facets: GraphFolderFacets = decode(&response)?;
        if facets.folder.is_none() || facets.root.is_some() {
            return Err(AuthorizationError::PermissionDenied);
        }
        let role = if writable { "write" } else { "read" };
        let response = self
            .request(
                Method::POST,
                &format!("{item}/permissions"),
                Some(json!({
                    "grantedToV2": {"application": {"id": self.mount_client_id}},
                    "roles": [role],
                })),
                StatusCode::CREATED,
            )
            .await?;
        let permission: GraphPermission = decode(&response)?;
        if !valid_item_id(&permission.id) {
            return Err(AuthorizationError::Setup);
        }
        Ok(FolderSelection {
            config: Box::new(OneDriveConfig {
                access: OneDriveAccess::Selected { drive_id, item_id },
                ..self.mount_config.clone()
            }),
            permission_id: Some(permission.id),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphItem {
    id: String,
    name: String,
    folder: Option<Value>,
    parent_reference: Option<GraphParentReference>,
}

impl GraphItem {
    fn into_folder(self) -> Result<StorageFolder, AuthorizationError> {
        let drive_id = self
            .parent_reference
            .and_then(|parent| parent.drive_id)
            .ok_or(AuthorizationError::Setup)?;
        if !valid_item_id(&drive_id) || !valid_item_id(&self.id) {
            return Err(AuthorizationError::Setup);
        }
        let id = serde_json::to_string(&(drive_id, self.id))
            .map_err(|_| AuthorizationError::Setup)?;
        Ok(StorageFolder {
            id,
            name: self.name,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphParentReference {
    drive_id: Option<String>,
}

#[derive(Deserialize)]
struct GraphChildren {
    value: Vec<GraphItem>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
}

#[derive(Deserialize)]
struct GraphFolderFacets {
    folder: Option<Value>,
    root: Option<Value>,
}

#[derive(Deserialize)]
struct GraphPermission {
    id: String,
}

fn decode<T: serde::de::DeserializeOwned>(
    response: &oauth2::HttpResponse,
) -> Result<T, AuthorizationError> {
    serde_json::from_slice(response.body())
        .map_err(|_| AuthorizationError::Setup)
}

fn parse_folder_id(id: &str) -> Result<(String, String), AuthorizationError> {
    let (drive_id, item_id): (String, String) =
        serde_json::from_str(id).map_err(|_| AuthorizationError::Setup)?;
    if !valid_item_id(&drive_id) || !valid_item_id(&item_id) {
        return Err(AuthorizationError::Setup);
    }
    Ok((drive_id, item_id))
}

fn item_url(
    folder_id: Option<&str>,
    suffix: &str,
) -> Result<String, AuthorizationError> {
    let Some(folder_id) = folder_id else {
        return Ok(format!("{GRAPH_ENDPOINT}/me/drive/root{suffix}"));
    };
    let (drive_id, item_id) = parse_folder_id(folder_id)?;
    Ok(drive_item_url(GRAPH_ENDPOINT, &drive_id, &item_id, suffix))
}

fn next_url(value: &str) -> Result<String, AuthorizationError> {
    let url = url::Url::parse(value).map_err(|_| AuthorizationError::Setup)?;
    if url.fragment().is_some()
        || !url
            .as_str()
            .strip_prefix(GRAPH_ENDPOINT)
            .is_some_and(|suffix| suffix.starts_with('/'))
    {
        return Err(AuthorizationError::Setup);
    }
    Ok(url.into())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{GRAPH_ENDPOINT, OneDriveConfig, OneDriveFolderPicker};
    use crate::{
        domain::{AuthorizationError, FolderPicker, StorageFolder},
        storages::onedrive::{
            GrantBinding, GrantScope,
            test_utils::{FakeOAuthRuntime, connector},
        },
    };
    use serde_json::{Value, json};

    fn draft(setup: &str, mount: &str) -> OneDriveConfig {
        serde_json::from_value(json!({
            "client_id": mount,
            "setup_client_id": setup,
            "access": {"mode": "selected"},
        }))
        .expect("selected draft")
    }

    fn picker(fake: &FakeOAuthRuntime) -> OneDriveFolderPicker {
        OneDriveFolderPicker {
            connector: connector(fake),
            mount_config: draft("setup-app", "runtime-app"),
            mount_client_id: "runtime-app".into(),
        }
    }

    #[test]
    fn rejects_missing_or_matching_registrations() {
        for (setup, mount) in
            [(" ", "mount"), ("setup", " "), (" SetUp ", "setup")]
        {
            assert_eq!(
                OneDriveFolderPicker::new(
                    draft(setup, mount),
                    "picker".into(),
                    None,
                )
                .expect_err("separate app registrations"),
                AuthorizationError::Setup,
            );
        }

        let mut implicit = draft(" Compiled-App ", "unused");
        implicit.client_id = None;
        assert_eq!(
            OneDriveFolderPicker::new(
                implicit,
                "picker".into(),
                Some("compiled-app"),
            )
            .expect_err("the effective runtime registration also cannot match"),
            AuthorizationError::Setup,
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn setup_sign_in_resumes_only_for_the_original_runtime_app() {
        let picker = |mount| {
            OneDriveFolderPicker::new(
                draft("setup-app", mount),
                "mount".into(),
                None,
            )
            .expect("picker")
        };
        let original = picker("RUNTIME-APP");
        let flow = original
            .authorization()
            .and_then(|auth| auth.redirect())
            .expect("redirect flow");
        let redirect = flow
            .begin_redirect("https://example.test/callback")
            .await
            .expect("start setup");
        let other = picker("other-app");
        let other_flow = other
            .authorization()
            .and_then(|auth| auth.redirect())
            .expect("redirect flow");
        assert_eq!(
            other_flow.resume_redirect(&redirect.continuation),
            Err(AuthorizationError::InvalidCallback),
        );
        let resumed = picker("runtime-app");
        resumed
            .authorization()
            .and_then(|auth| auth.redirect())
            .expect("redirect flow")
            .resume_redirect(&redirect.continuation)
            .expect("same app can resume setup");
    }

    #[test]
    fn picker_debug_does_not_disclose_setup_tokens() {
        let fake = FakeOAuthRuntime::new(1000);
        let debug = format!("{:?}", picker(&fake));
        assert!(!debug.contains("opaque-old-access"));
        assert!(!debug.contains("old-refresh"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn lists_only_folders_across_graph_pages() {
        let fake = FakeOAuthRuntime::new(1000);
        let next = "https://graph.microsoft.com/v1.0/me/drive/root/children?$skiptoken=opaque%2Ftoken";
        fake.push_json(200, json!({
            "value": [
                {"id": "file", "name": "Photo.jpg", "file": {}},
                {"id": "id-1", "name": "Documents", "folder": {}, "parentReference": {"driveId": "drive"}},
            ],
            "@odata.nextLink": next,
        }));
        fake.push_json(200, json!({"value": [
            {"id": "id-2", "name": "Pictures", "folder": {}, "parentReference": {"driveId": "drive"}},
        ]}));
        let folders = picker(&fake).list(None).await.expect("folders");
        assert_eq!(
            folders,
            [
                StorageFolder {
                    name: "Documents".into(),
                    id: r#"["drive","id-1"]"#.into(),
                },
                StorageFolder {
                    name: "Pictures".into(),
                    id: r#"["drive","id-2"]"#.into(),
                },
            ]
        );
        let requests = fake.requests();
        assert_eq!(
            requests[0].url,
            "https://graph.microsoft.com/v1.0/me/drive/root/children?$select=id,name,folder,parentReference"
        );
        assert_eq!(requests[1].url, next);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pagination_cannot_send_the_setup_token_outside_graph_v1() {
        for next in [
            "https://graph.microsoft.com.example/v1.0/me/drive/root/children",
            "https://graph.microsoft.com:8443/v1.0/me/drive/root/children",
            "https://graph.microsoft.com/v1.0/%2e%2e/beta/me/drive/root/children",
        ] {
            let fake = FakeOAuthRuntime::new(1000);
            fake.push_json(200, json!({"value": [], "@odata.nextLink": next}));
            assert_eq!(
                picker(&fake).list(None).await,
                Err(AuthorizationError::Setup)
            );
            assert_eq!(fake.requests().len(), 1);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn creates_a_child_without_overwriting_existing_items() {
        let fake = FakeOAuthRuntime::new(1000);
        fake.push_json(
            201,
            json!({
                "id": "new-item", "name": "New Folder", "folder": {},
                "parentReference": {"driveId": "drive/id"},
            }),
        );
        let folder = picker(&fake)
            .create(Some(r#"["drive/id","item%/id"]"#), "New Folder")
            .await
            .expect("created folder");
        assert_eq!(
            folder,
            StorageFolder {
                name: "New Folder".into(),
                id: r#"["drive/id","new-item"]"#.into(),
            }
        );
        let requests = fake.requests();
        let request = &requests[0];
        assert_eq!(request.method, "POST");
        assert_eq!(
            request.url,
            "https://graph.microsoft.com/v1.0/drives/drive%2Fid/items/item%25%2Fid/children"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&request.body).expect("Graph JSON"),
            json!({"name": "New Folder", "folder": {}, "@microsoft.graph.conflictBehavior": "fail"}),
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn grants_only_the_requested_role_at_the_selected_item() {
        for (writable, role) in [(false, "read"), (true, "write")] {
            let fake = FakeOAuthRuntime::new(1000);
            fake.push_json(200, json!({"folder": {}}));
            fake.push_json(201, json!({"id": "permission"}));
            let selection = picker(&fake)
                .select(r#"["drive","folder"]"#, writable)
                .await
                .expect("setup grant");
            assert_eq!(selection.permission_id.as_deref(), Some("permission"));
            let requests = fake.requests();
            let request = &requests[1];
            assert_eq!(request.method, "POST");
            assert_eq!(
                request.url,
                "https://graph.microsoft.com/v1.0/drives/drive/items/folder/permissions"
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&request.body)
                    .expect("Graph JSON"),
                json!({"grantedToV2": {"application": {"id": "runtime-app"}}, "roles": [role]}),
            );
            assert!(request.headers.iter().any(|(name, value)| {
                name == "authorization" && value == "Bearer opaque-old-access"
            }));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_grant_responses_without_a_valid_permission_id() {
        for response in [json!({}), json!({"id": " "})] {
            let fake = FakeOAuthRuntime::new(1000);
            fake.push_json(200, json!({"folder": {}}));
            fake.push_json(201, response);
            assert!(matches!(
                picker(&fake).select(r#"["drive","folder"]"#, false).await,
                Err(AuthorizationError::Setup)
            ));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn grants_to_the_effective_app_without_saving_defaults_or_credentials()
     {
        for (explicit, effective) in
            [(Some("runtime-app"), "runtime-app"), (None, "compiled-app")]
        {
            let mut draft = draft("setup-app", "runtime-app");
            draft.client_id = explicit.map(str::to_owned);
            draft.root = "existing/path".into();
            draft.token_expiry_buffer_secs = Some(42);
            draft.access_token = Some("old-runtime-access".into());
            draft.refresh_token = Some("old-runtime-refresh".into());
            draft.expires_at = Some(1000);
            draft.scopes = Some(vec!["old-runtime-scope".into()]);
            draft.binding = Some(GrantBinding::new(
                effective,
                GRAPH_ENDPOINT,
                GrantScope::Selected,
            ));
            draft.credential_generation = 7;

            let mut picker = OneDriveFolderPicker::new(
                draft,
                "drive".into(),
                Some("compiled-app"),
            )
            .expect("picker");
            assert!(matches!(
                picker.connector.request_credentials(None).await,
                Err(AuthorizationError::SignInRequired)
            ));

            let fake = FakeOAuthRuntime::new(1000);
            fake.push_json(200, json!({"folder": {}}));
            fake.push_json(201, json!({"id": "permission"}));
            picker.connector = connector(&fake);
            let selection = picker
                .select(r#"["drive","folder"]"#, false)
                .await
                .expect("granted mount configuration");
            assert_eq!(
                serde_json::from_slice::<Value>(&fake.requests()[1].body)
                    .expect("Graph JSON")["grantedToV2"]["application"]["id"],
                effective,
            );
            let mut expected = json!({
                "type": "onedrive",
                "access": {"mode": "selected", "drive_id": "drive", "item_id": "folder"},
                "root": "existing/path",
                "endpoint": "https://graph.microsoft.com/v1.0",
                "access_token": null,
                "refresh_token": null,
                "token_expiry_buffer_secs": 42,
            });
            if let Some(client_id) = explicit {
                expected["client_id"] = json!(client_id);
            }
            assert_eq!(
                serde_json::to_value(selection.config)
                    .expect("tagged configuration"),
                expected,
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_files_and_drive_roots_without_granting_permissions() {
        for facets in [json!({"file": {}}), json!({"folder": {}, "root": {}})] {
            let fake = FakeOAuthRuntime::new(1000);
            fake.push_json(200, facets);
            assert!(matches!(
                picker(&fake)
                    .select(r#"["drive","not-selectable"]"#, true)
                    .await,
                Err(AuthorizationError::PermissionDenied)
            ));
            assert_eq!(fake.requests().len(), 1);
            assert_eq!(fake.requests()[0].method, "GET");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_malformed_empty_and_dot_ids_before_sending_requests() {
        let fake = FakeOAuthRuntime::new(1000);
        let picker = picker(&fake);
        for id in [
            "not a folder ID",
            r#"["drive"]"#,
            r#"["","item"]"#,
            r#"["drive",""]"#,
            r#"[".","item"]"#,
            r#"["drive",".."]"#,
        ] {
            assert!(matches!(
                picker.select(id, false).await,
                Err(AuthorizationError::Setup)
            ));
            assert_eq!(
                picker.list(Some(id)).await,
                Err(AuthorizationError::Setup)
            );
            assert_eq!(
                picker.create(Some(id), "Folder").await,
                Err(AuthorizationError::Setup)
            );
        }
        assert!(fake.requests().is_empty());
    }
}
