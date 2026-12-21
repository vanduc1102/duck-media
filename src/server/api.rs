use super::*;

impl Server {
    pub(super) async fn handle_update(
        &self,
        req: Request,
        relative_path: &str,
        res: &mut Response,
    ) -> Result<()> {
        let method = req.method().clone();
        let head_only = method == Method::HEAD;
        if relative_path == VERSION_PATH {
            if method != Method::GET && !head_only {
                DuckMediaErrorCode::MethodNotAllowed.respond(res);
                return Ok(());
            }
            let status = update::check_latest().await;
            respond_json(res, StatusCode::OK, &status, head_only)?;
            return Ok(());
        }

        if method != Method::POST {
            DuckMediaErrorCode::MethodNotAllowed.respond(res);
            return Ok(());
        }

        let authorization = req.headers().get(AUTHORIZATION).cloned();
        let request_target = req.uri().to_string();
        let user = match self
            .args
            .auth
            .identify(
                relative_path,
                &method,
                &request_target,
                authorization.as_ref(),
                None,
            )
            .await
        {
            Ok(user) => user,
            Err(stale) => {
                self.auth_reject(res, stale)?;
                return Ok(());
            }
        };
        let can_upgrade = self
            .args
            .auth
            .user_guard(user.as_deref(), "", &Method::POST, &self.args.serve_path)
            .await
            .is_some_and(|access| access.perm().readwrite());
        if !can_upgrade {
            DuckMediaErrorCode::Forbidden.respond(res);
            return Ok(());
        }
        if self
            .upgrading
            .compare_exchange(
                false,
                true,
                atomic::Ordering::AcqRel,
                atomic::Ordering::Acquire,
            )
            .is_err()
        {
            respond_json(
                res,
                StatusCode::CONFLICT,
                &serde_json::json!({ "error": "An upgrade is already in progress." }),
                false,
            )?;
            return Ok(());
        }
        let result = update::upgrade_to_latest().await;
        self.upgrading.store(false, atomic::Ordering::Release);
        match result {
            Ok(result) => {
                respond_json(res, StatusCode::OK, &result, false)?;
            }
            Err(err) => {
                respond_json(
                    res,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &serde_json::json!({ "error": err.to_string() }),
                    false,
                )?;
            }
        }
        Ok(())
    }

    pub(super) async fn handle_tasks(
        &self,
        req: Request,
        relative_path: &str,
        authorization: Option<&HeaderValue>,
        request_target: &str,
        token: Option<&String>,
        res: &mut Response,
    ) -> Result<()> {
        let method = req.method().clone();
        let user = match self
            .args
            .auth
            .identify(relative_path, &method, request_target, authorization, token)
            .await
        {
            Ok(user) => user,
            Err(stale) => {
                self.auth_reject(res, stale)?;
                return Ok(());
            }
        };
        let suffix = relative_path.strip_prefix(TASKS_PATH).unwrap_or("");
        let mut parts = suffix.split('/').filter(|part| !part.is_empty());
        let first = parts.next();
        let second = parts.next();
        if parts.next().is_some() {
            DuckMediaErrorCode::InvalidPath.respond(res);
            return Ok(());
        }
        let head_only = method == Method::HEAD;
        match (first, second) {
            (None, None) => match method {
                Method::GET | Method::HEAD => {
                    let tasks: Vec<TaskSnapshot> = self
                        .tasks
                        .list()
                        .into_iter()
                        .filter(|task| task.is_owned_by(user.as_deref()))
                        .map(|task| task.snapshot())
                        .collect();
                    respond_json(res, StatusCode::OK, &tasks, head_only)?;
                }
                Method::POST => {
                    let body = req.into_body().collect().await?.to_bytes();
                    if body.len() > 64 * 1024 {
                        DuckMediaErrorCode::InvalidTask.respond(res);
                        return Ok(());
                    }
                    let input: TaskRequest = match serde_json::from_slice(&body) {
                        Ok(input) => input,
                        Err(_) => {
                            DuckMediaErrorCode::InvalidTask.respond(res);
                            return Ok(());
                        }
                    };
                    self.create_task(input, user, res).await?;
                }
                _ => DuckMediaErrorCode::MethodNotAllowed.respond(res),
            },
            (Some(id_part), None) => {
                let id = match parse_task_id(id_part) {
                    Some(id) => id,
                    None => {
                        DuckMediaErrorCode::InvalidTask.respond(res);
                        return Ok(());
                    }
                };
                match method {
                    Method::GET | Method::HEAD => {
                        match self
                            .tasks
                            .get(id)
                            .filter(|task| task.is_owned_by(user.as_deref()))
                        {
                            Some(task) => {
                                respond_json(res, StatusCode::OK, &task.snapshot(), head_only)?;
                            }
                            None => DuckMediaErrorCode::TaskNotFound.respond(res),
                        }
                    }
                    Method::DELETE => {
                        self.cancel_task(id, user.as_deref(), res)?;
                    }
                    _ => DuckMediaErrorCode::MethodNotAllowed.respond(res),
                }
            }
            (Some(id_part), Some("cancel")) => {
                if method != Method::POST && method != Method::DELETE {
                    DuckMediaErrorCode::MethodNotAllowed.respond(res);
                    return Ok(());
                }
                let id = match parse_task_id(id_part) {
                    Some(id) => id,
                    None => {
                        DuckMediaErrorCode::InvalidTask.respond(res);
                        return Ok(());
                    }
                };
                self.cancel_task(id, user.as_deref(), res)?;
            }
            _ => DuckMediaErrorCode::InvalidPath.respond(res),
        }
        Ok(())
    }

    pub(super) async fn create_task(
        &self,
        input: TaskRequest,
        user: Option<String>,
        res: &mut Response,
    ) -> Result<()> {
        let is_media = input.action.is_media();
        if is_media && !self.args.media.allow_media {
            DuckMediaErrorCode::MediaDisabled.respond(res);
            return Ok(());
        }
        if is_media {
            if let Some(profile) = &input.profile {
                let valid = self
                    .media
                    .as_ref()
                    .is_some_and(|m| m.profiles.get(profile).is_some());
                if !valid {
                    let ids = self
                        .media
                        .as_ref()
                        .map(|m| m.profiles.ids().join(", "))
                        .unwrap_or_default();
                    DuckMediaErrorCode::InvalidMedia.respond_with(
                        res,
                        &format!("Unknown media profile '{profile}' (valid: {ids})"),
                    );
                    return Ok(());
                }
            }
        }
        let media_read_only = matches!(
            input.action,
            TaskAction::CompatScan | TaskAction::SubtitleSearch
        );
        if !media_read_only && input.action != TaskAction::Info && !self.args.allow_upload {
            DuckMediaErrorCode::UploadDisabled.respond(res);
            return Ok(());
        }
        if input.action == TaskAction::Move && !self.args.allow_delete {
            DuckMediaErrorCode::DeleteDisabled.respond(res);
            return Ok(());
        }
        let source_rel = if input.source.trim_matches('/').is_empty()
            && matches!(input.action, TaskAction::Info | TaskAction::CompatScan)
        {
            String::new()
        } else {
            match self.resolve_task_path(&input.source) {
                Some(path) => path,
                None => {
                    DuckMediaErrorCode::InvalidPath.respond(res);
                    return Ok(());
                }
            }
        };
        let dest_rel = if matches!(
            input.action,
            TaskAction::Info
                | TaskAction::CompatScan
                | TaskAction::SubtitleSearch
                | TaskAction::SubtitleDownload
                | TaskAction::SubtitleFetch
        ) {
            // Info/scan tasks have no destination; report the source as both.
            source_rel.clone()
        } else if matches!(input.action, TaskAction::Normalize | TaskAction::Convert)
            && input.destination.trim().is_empty()
        {
            derived_mp4_rel(&source_rel)
        } else {
            match self.resolve_task_path(&input.destination) {
                Some(path) => path,
                None => {
                    DuckMediaErrorCode::InvalidDestination.respond(res);
                    return Ok(());
                }
            }
        };
        let (Some(source_abs), Some(dest_abs)) =
            (self.join_path(&source_rel), self.join_path(&dest_rel))
        else {
            DuckMediaErrorCode::InvalidDestination.respond(res);
            return Ok(());
        };
        if !is_media
            && input.action != TaskAction::Info
            && (source_abs.starts_with(&dest_abs) || dest_abs.starts_with(&source_abs))
        {
            DuckMediaErrorCode::InvalidTask.respond_with(
                res,
                "Invalid Task Request: source and destination must not overlap",
            );
            return Ok(());
        }
        let meta = match fs::symlink_metadata(&source_abs).await {
            Ok(meta) => meta,
            Err(_) => {
                status_not_found(res);
                return Ok(());
            }
        };
        if self.guard_root_contained(&source_abs).await {
            DuckMediaErrorCode::InvalidPath.respond(res);
            return Ok(());
        }
        if self.guard_root_contained(&dest_abs).await {
            DuckMediaErrorCode::InvalidDestination.respond(res);
            return Ok(());
        }
        if matches!(
            input.action,
            TaskAction::Normalize
                | TaskAction::Convert
                | TaskAction::SubtitleSearch
                | TaskAction::SubtitleDownload
        ) && !meta.is_file()
        {
            DuckMediaErrorCode::InvalidMedia
                .respond_with(res, "Invalid Media Request: source must be a media file");
            return Ok(());
        }
        if input.action == TaskAction::Convert {
            let is_mkv = source_abs
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("mkv"));
            if !is_mkv {
                DuckMediaErrorCode::InvalidMedia.respond_with(
                    res,
                    "Invalid Media Request: convert requires an .mkv source",
                );
                return Ok(());
            }
        }
        if input.action == TaskAction::SubtitleDownload && input.file_id.is_none() {
            DuckMediaErrorCode::InvalidMedia
                .respond_with(res, "Invalid Media Request: file_id is required");
            return Ok(());
        }
        let source_method = match input.action {
            TaskAction::Move => Method::DELETE,
            TaskAction::Info
            | TaskAction::CompatScan
            | TaskAction::Normalize
            | TaskAction::Convert
            | TaskAction::SubtitleSearch => Method::GET,
            TaskAction::Copy | TaskAction::SubtitleDownload | TaskAction::SubtitleFetch => {
                Method::PUT
            }
        };
        let Some(source_access) = self
            .args
            .auth
            .user_guard(
                user.as_deref(),
                &source_rel,
                &source_method,
                &self.args.serve_path,
            )
            .await
        else {
            DuckMediaErrorCode::Forbidden.respond(res);
            return Ok(());
        };
        if input.action == TaskAction::Move
            && meta.is_dir()
            && source_access.has_stricter_descendant(AccessPerm::ReadWrite)
        {
            DuckMediaErrorCode::ReadonlyDescendant.respond(res);
            return Ok(());
        }
        if !matches!(
            input.action,
            TaskAction::Info | TaskAction::CompatScan | TaskAction::SubtitleSearch
        ) {
            let Some(dest_access) = self
                .args
                .auth
                .user_guard(
                    user.as_deref(),
                    &dest_rel,
                    &Method::PUT,
                    &self.args.serve_path,
                )
                .await
            else {
                DuckMediaErrorCode::Forbidden.respond(res);
                return Ok(());
            };
            if let Ok(dest_meta) = fs::symlink_metadata(&dest_abs).await {
                if input.action == TaskAction::Copy
                    && input.conflict != ConflictPolicy::Skip
                    && !self.args.allow_delete
                {
                    DuckMediaErrorCode::DeleteDisabled.respond(res);
                    return Ok(());
                }
                if matches!(input.action, TaskAction::Normalize | TaskAction::Convert)
                    && dest_meta.is_file()
                    && input.conflict != ConflictPolicy::Skip
                    && !self.args.allow_delete
                    && dest_abs != source_abs
                {
                    DuckMediaErrorCode::DeleteDisabled.respond(res);
                    return Ok(());
                }
                if dest_meta.is_dir() && dest_access.has_stricter_descendant(AccessPerm::ReadWrite)
                {
                    DuckMediaErrorCode::ReadonlyDescendant.respond(res);
                    return Ok(());
                }
            }
        }
        if input.action == TaskAction::Move
            && self.args.auth.has_rules()
            && source_abs.parent() != dest_abs.parent()
            && contains_symlink(&source_abs).await
        {
            DuckMediaErrorCode::Forbidden.respond_with(
                res,
                "Forbidden: cannot move symlinks when access rules are enabled",
            );
            return Ok(());
        }
        let replace_source = matches!(input.action, TaskAction::Normalize | TaskAction::Convert)
            && input
                .replace_source
                .unwrap_or(input.action == TaskAction::Normalize);
        if replace_source && !self.args.allow_delete {
            DuckMediaErrorCode::DeleteDisabled.respond(res);
            return Ok(());
        }
        let languages: Vec<String> = input
            .languages
            .as_deref()
            .map(|raw| {
                raw.split(',')
                    .map(|l| l.trim().to_lowercase())
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let languages = if languages.is_empty() {
            self.media
                .as_ref()
                .map(|m| m.subtitle_languages.clone())
                .unwrap_or_default()
        } else {
            languages
        };
        let subtitle_language = input
            .language
            .clone()
            .or_else(|| languages.first().cloned());
        let normalize_lang = |value: Option<String>| -> Option<String> {
            value
                .map(|v| v.trim().to_lowercase())
                .filter(|v| !v.is_empty())
        };
        let audio_language = normalize_lang(input.audio_language.clone());
        let preferred_subtitle_language = normalize_lang(input.subtitle_language.clone());
        let spec = TaskSpec {
            action: input.action,
            source: format!("/{source_rel}"),
            destination: format!("/{dest_rel}"),
            source_abs,
            destination_abs: dest_abs,
            owner: user,
            conflict: input.conflict,
            auth: self.args.auth.clone(),
            serve_root: self.args.serve_path.clone(),
            media: self.media.clone(),
            profile: input.profile.clone(),
            languages,
            subtitle_file_id: input.file_id,
            subtitle_language,
            replace_source,
            audio_language,
            preferred_subtitle_language,
            force: input.force,
        };
        let Some(task) = self.tasks.create(spec) else {
            DuckMediaErrorCode::TooManyTasks.respond(res);
            return Ok(());
        };
        respond_json(res, StatusCode::CREATED, &task.snapshot(), false)
    }

    pub(super) async fn handle_media(
        &self,
        req: Request,
        relative_path: &str,
        res: &mut Response,
    ) -> Result<()> {
        let method = req.method().clone();
        let head_only = method == Method::HEAD;
        let authorization = req.headers().get(AUTHORIZATION).cloned();
        let request_target = req.uri().to_string();
        let token = req.uri().query().and_then(|q| {
            form_urlencoded::parse(q.as_bytes())
                .find(|(key, _)| key == "token")
                .map(|(_, value)| value.into_owned())
        });
        let user = match self
            .args
            .auth
            .identify(
                relative_path,
                &method,
                &request_target,
                authorization.as_ref(),
                token.as_ref(),
            )
            .await
        {
            Ok(user) => user,
            Err(stale) => {
                self.auth_reject(res, stale)?;
                return Ok(());
            }
        };

        if !self.args.media.allow_media {
            DuckMediaErrorCode::MediaDisabled.respond(res);
            return Ok(());
        }
        let Some(media) = self.media.clone() else {
            DuckMediaErrorCode::MediaDisabled.respond(res);
            return Ok(());
        };
        let suffix = relative_path.strip_prefix(MEDIA_PATH).unwrap_or("");
        let parts: Vec<&str> = suffix.split('/').filter(|p| !p.is_empty()).collect();
        let query_string = req.uri().query().unwrap_or_default().to_string();
        let query_param = |name: &str| -> Option<String> {
            form_urlencoded::parse(query_string.as_bytes())
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        match parts.as_slice() {
            ["tools"] => match method.as_str() {
                "GET" | "HEAD" => {
                    let toolchain = media.detect();
                    let status =
                        toolchain.status_json(&media.tools_dir, media.install_missing_tools);
                    respond_json(res, StatusCode::OK, &status, head_only)?;
                }
                _ => DuckMediaErrorCode::MethodNotAllowed.respond(res),
            },
            ["probe"] => match method.as_str() {
                "GET" | "HEAD" => {
                    let Some(raw_path) = query_param("path") else {
                        DuckMediaErrorCode::InvalidMedia
                            .respond_with(res, "Missing path parameter");
                        return Ok(());
                    };
                    let Some(rel) = self.resolve_task_path(&raw_path) else {
                        DuckMediaErrorCode::InvalidPath.respond(res);
                        return Ok(());
                    };
                    let Some(abs) = self.join_path(&rel) else {
                        DuckMediaErrorCode::InvalidPath.respond(res);
                        return Ok(());
                    };
                    if self.guard_root_contained(&abs).await {
                        status_not_found(res);
                        return Ok(());
                    }
                    if self
                        .args
                        .auth
                        .user_guard(user.as_deref(), &rel, &Method::GET, &self.args.serve_path)
                        .await
                        .is_none()
                    {
                        DuckMediaErrorCode::Forbidden.respond(res);
                        return Ok(());
                    }
                    let Ok(meta) = fs::symlink_metadata(&abs).await else {
                        status_not_found(res);
                        return Ok(());
                    };
                    if !meta.is_file() {
                        status_not_found(res);
                        return Ok(());
                    }
                    let Some(ffprobe) = media.detect().ffprobe else {
                        DuckMediaErrorCode::ToolsMissing.respond(res);
                        return Ok(());
                    };
                    match crate::media::probe::probe_cached(
                        media.store.as_deref(),
                        &ffprobe,
                        &abs,
                        &meta,
                    )
                    .await
                    {
                        Ok(info) => respond_json(res, StatusCode::OK, &info, head_only)?,
                        Err(err) => {
                            DuckMediaErrorCode::InvalidMedia.respond_with(res, &err.to_string())
                        }
                    }
                }
                _ => DuckMediaErrorCode::MethodNotAllowed.respond(res),
            },
            ["profiles"] => match method.as_str() {
                "GET" | "HEAD" => {
                    let payload = serde_json::json!({
                        "default": media.profiles.default_id,
                        "profiles": media.profiles.list,
                    });
                    respond_json(res, StatusCode::OK, &payload, head_only)?;
                }
                _ => DuckMediaErrorCode::MethodNotAllowed.respond(res),
            },
            ["subtitles", "settings"] => match method.as_str() {
                "GET" | "HEAD" => {
                    let Some(store) = &media.store else {
                        DuckMediaErrorCode::InvalidMedia
                            .respond_with(res, "Persistence is unavailable");
                        return Ok(());
                    };
                    let saved = store.opensubtitles_settings();
                    let payload = serde_json::json!({
                        "base_url": saved.base_url,
                        "username": saved.username.unwrap_or_default(),
                        "has_password": saved.password.is_some(),
                        "has_api_key": saved.api_key.is_some(),
                    });
                    respond_json(res, StatusCode::OK, &payload, head_only)?;
                }
                "POST" => {
                    let Some(store) = &media.store else {
                        DuckMediaErrorCode::InvalidMedia
                            .respond_with(res, "Persistence is unavailable");
                        return Ok(());
                    };
                    let can_save = self
                        .args
                        .auth
                        .user_guard(user.as_deref(), "", &Method::POST, &self.args.serve_path)
                        .await
                        .is_some_and(|access| access.perm().readwrite());
                    if !can_save {
                        DuckMediaErrorCode::Forbidden.respond(res);
                        return Ok(());
                    }
                    let body = req.into_body().collect().await?.to_bytes();
                    if body.len() > 64 * 1024 {
                        DuckMediaErrorCode::InvalidMedia.respond(res);
                        return Ok(());
                    }
                    let input: serde_json::Value = match serde_json::from_slice(&body) {
                        Ok(v) => v,
                        Err(_) => {
                            DuckMediaErrorCode::InvalidMedia.respond(res);
                            return Ok(());
                        }
                    };
                    let field = |name: &str| -> Option<String> {
                        input
                            .get(name)
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                    };
                    let base_url = field("base_url");
                    if let Some(url) = &base_url {
                        let trimmed = url.trim().trim_end_matches('/');
                        if !trimmed.is_empty()
                            && !trimmed.starts_with("http://")
                            && !trimmed.starts_with("https://")
                        {
                            DuckMediaErrorCode::InvalidMedia.respond_with(
                                res,
                                "Invalid Media Request: API endpoint must start with http:// or https://",
                            );
                            return Ok(());
                        }
                    }
                    store.save_opensubtitles_settings(
                        base_url.as_deref(),
                        field("username").as_deref(),
                        field("password").as_deref(),
                        field("api_key").as_deref(),
                    );
                    let saved = store.opensubtitles_settings();
                    let payload = serde_json::json!({
                        "base_url": saved.base_url,
                        "username": saved.username.unwrap_or_default(),
                        "has_password": saved.password.is_some(),
                        "has_api_key": saved.api_key.is_some(),
                    });
                    respond_json(res, StatusCode::OK, &payload, false)?;
                }
                _ => DuckMediaErrorCode::MethodNotAllowed.respond(res),
            },
            ["subtitles", "tracks"] => match method.as_str() {
                "GET" | "HEAD" => {
                    let Some(raw_path) = query_param("path") else {
                        DuckMediaErrorCode::InvalidMedia
                            .respond_with(res, "Missing path parameter");
                        return Ok(());
                    };
                    let Some(rel) = self.resolve_task_path(&raw_path) else {
                        DuckMediaErrorCode::InvalidPath.respond(res);
                        return Ok(());
                    };
                    let Some(abs) = self.join_path(&rel) else {
                        DuckMediaErrorCode::InvalidPath.respond(res);
                        return Ok(());
                    };
                    if self.guard_root_contained(&abs).await {
                        status_not_found(res);
                        return Ok(());
                    }
                    if self
                        .args
                        .auth
                        .user_guard(user.as_deref(), &rel, &Method::GET, &self.args.serve_path)
                        .await
                        .is_none()
                    {
                        DuckMediaErrorCode::Forbidden.respond(res);
                        return Ok(());
                    }
                    let Ok(meta) = fs::symlink_metadata(&abs).await else {
                        status_not_found(res);
                        return Ok(());
                    };
                    if !meta.is_file() {
                        status_not_found(res);
                        return Ok(());
                    }
                    let stem = abs
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let media_url = format!("{}{}", self.args.uri_prefix, encode_uri(&rel));
                    let mut tracks: Vec<serde_json::Value> = Vec::new();
                    // Sidecar .srt files next to the media file.
                    let mut sidecars: Vec<(String, String)> = Vec::new();
                    if let Some(dir) = abs.parent() {
                        if let Ok(entries) = std::fs::read_dir(dir) {
                            for entry in entries.flatten() {
                                let name = entry.file_name().to_string_lossy().into_owned();
                                if name == format!("{stem}.srt") {
                                    sidecars.push(("und".into(), "vtt".into()));
                                } else if let Some(rest) = name.strip_prefix(&format!("{stem}.")) {
                                    if let Some(lang) = rest.strip_suffix(".srt") {
                                        if !lang.is_empty() && !lang.contains('.') {
                                            let query =
                                                format!("vtt&lang={}", urlencoding::encode(lang));
                                            sidecars.push((lang.to_string(), query));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    sidecars.sort();
                    sidecars.dedup();
                    for (lang, query) in sidecars {
                        tracks.push(serde_json::json!({
                            "kind": "sidecar",
                            "language": lang,
                            "label": format!("{lang} (sidecar)"),
                            "query": query,
                            "url": format!("{media_url}?{query}"),
                        }));
                    }
                    // Embedded text subtitle streams (best-effort ffprobe).
                    if let Some(ffprobe) = media.detect().ffprobe {
                        if let Ok(info) = crate::media::probe::probe_file(&ffprobe, &abs).await {
                            for sub in info.subtitles {
                                if crate::media::convert::is_text_subtitle_codec(&sub.codec) {
                                    let lang = sub
                                        .language
                                        .clone()
                                        .filter(|l| !l.is_empty())
                                        .unwrap_or_else(|| "und".into());
                                    let label = sub
                                        .title
                                        .clone()
                                        .filter(|t| !t.trim().is_empty())
                                        .unwrap_or_else(|| format!("{lang} ({})", sub.codec));
                                    let query = format!("vtt&track={}", sub.index);
                                    tracks.push(serde_json::json!({
                                        "kind": "embedded",
                                        "language": lang,
                                        "label": label,
                                        "query": query,
                                        "url": format!("{media_url}?{query}"),
                                    }));
                                }
                            }
                        }
                    }
                    let payload = serde_json::json!({"tracks": tracks});
                    respond_json(res, StatusCode::OK, &payload, head_only)?;
                }
                _ => DuckMediaErrorCode::MethodNotAllowed.respond(res),
            },
            ["scans"] => match method.as_str() {
                "GET" | "HEAD" => {
                    let Some(store) = &media.store else {
                        DuckMediaErrorCode::InvalidMedia
                            .respond_with(res, "Persistence is unavailable");
                        return Ok(());
                    };
                    let scans = match query_param("path") {
                        Some(path) if !path.is_empty() => store.list_scans(&path),
                        _ => store.list_recent_scans(50),
                    };
                    let payload = serde_json::json!({"scans": scans});
                    respond_json(res, StatusCode::OK, &payload, head_only)?;
                }
                _ => DuckMediaErrorCode::MethodNotAllowed.respond(res),
            },
            ["scans", id] => match method.as_str() {
                "GET" | "HEAD" => {
                    let Some(store) = &media.store else {
                        DuckMediaErrorCode::InvalidMedia
                            .respond_with(res, "Persistence is unavailable");
                        return Ok(());
                    };
                    let Ok(id) = id.parse::<i64>() else {
                        DuckMediaErrorCode::InvalidMedia.respond(res);
                        return Ok(());
                    };
                    match store.get_scan(id) {
                        Some(scan) => {
                            respond_json(res, StatusCode::OK, &scan, head_only)?;
                        }
                        None => status_not_found(res),
                    }
                }
                _ => DuckMediaErrorCode::MethodNotAllowed.respond(res),
            },
            ["jobs"] => match method.as_str() {
                "GET" | "HEAD" => {
                    let Some(store) = &media.store else {
                        DuckMediaErrorCode::InvalidMedia
                            .respond_with(res, "Persistence is unavailable");
                        return Ok(());
                    };
                    let limit = query_param("limit")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(50)
                        .clamp(1, 200);
                    let payload = serde_json::json!({"jobs": store.list_jobs(limit)});
                    respond_json(res, StatusCode::OK, &payload, head_only)?;
                }
                _ => DuckMediaErrorCode::MethodNotAllowed.respond(res),
            },
            ["tools", "install"] => {
                if method != Method::POST {
                    DuckMediaErrorCode::MethodNotAllowed.respond(res);
                    return Ok(());
                }
                let can_install = self
                    .args
                    .auth
                    .user_guard(user.as_deref(), "", &Method::POST, &self.args.serve_path)
                    .await
                    .is_some_and(|access| access.perm().readwrite());
                if !can_install {
                    DuckMediaErrorCode::Forbidden.respond(res);
                    return Ok(());
                }
                match media.ensure_tools().await {
                    Ok(toolchain) => {
                        let status =
                            toolchain.status_json(&media.tools_dir, media.install_missing_tools);
                        respond_json(res, StatusCode::OK, &status, false)?;
                    }
                    Err(err) => {
                        DuckMediaErrorCode::ToolsMissing.respond_with(res, &err.to_string());
                    }
                }
            }
            _ => DuckMediaErrorCode::InvalidPath.respond(res),
        }
        Ok(())
    }

    pub(super) fn cancel_task(
        &self,
        id: u64,
        user: Option<&str>,
        res: &mut Response,
    ) -> Result<()> {
        let Some(task) = self.tasks.get(id).filter(|task| task.is_owned_by(user)) else {
            DuckMediaErrorCode::TaskNotFound.respond(res);
            return Ok(());
        };
        task.cancel();
        respond_json(res, StatusCode::ACCEPTED, &task.snapshot(), false)
    }

    pub(super) async fn handle_tokengen(
        &self,
        relative_path: &str,
        user: Option<String>,
        head_only: bool,
        res: &mut Response,
    ) -> Result<()> {
        let user = match user {
            Some(user) => user,
            None => {
                self.auth_reject(res, false)?;
                return Ok(());
            }
        };
        let output = self.args.auth.generate_token(relative_path, &user)?;
        res.headers_mut()
            .typed_insert(ContentType::from(mime_guess::mime::TEXT_PLAIN_UTF_8));
        res.headers_mut()
            .typed_insert(ContentLength(output.len() as u64));
        if !head_only {
            *res.body_mut() = body_full(output);
        }
        Ok(())
    }
}

fn derived_mp4_rel(source_rel: &str) -> String {
    let path = Path::new(source_rel);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output".to_string());
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            format!("{}/{stem}.mp4", parent.to_string_lossy().trim_matches('/'))
        }
        _ => format!("{stem}.mp4"),
    }
}
