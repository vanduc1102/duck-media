use super::*;

impl Server {
    pub(super) async fn handle_cleanup(
        &self,
        path: &Path,
        kinds: &[String],
        user: Option<&str>,
    ) -> Result<CleanupResult> {
        let mut candidates: Vec<(PathBuf, bool)> = vec![];
        let mut walker = WalkDir::new(path)
            .min_depth(1)
            .follow_links(false)
            .into_iter();
        while let Some(entry) = walker.next() {
            let Ok(entry) = entry else {
                continue;
            };
            let name = get_file_name(entry.path());
            if !cleanup_name_matches(kinds, name) {
                continue;
            }
            let is_dir = entry.file_type().is_dir();
            candidates.push((entry.path().to_path_buf(), is_dir));
            if is_dir {
                walker.skip_current_dir();
            }
        }

        let mut result = CleanupResult::default();
        for (candidate, is_dir) in candidates {
            let rel_path = self.relative_parts(&candidate).join("/");
            let Some(entry_guard) = self
                .args
                .auth
                .user_guard(user, &rel_path, &Method::DELETE, &self.args.serve_path)
                .await
            else {
                result.skipped += 1;
                continue;
            };
            if is_dir && entry_guard.has_stricter_descendant(AccessPerm::ReadWrite) {
                result.skipped += 1;
                continue;
            }
            let outcome = if is_dir {
                fs::remove_dir_all(&candidate).await
            } else {
                fs::remove_file(&candidate).await
            };
            match outcome {
                Ok(()) => result.deleted += 1,
                Err(_) => result.failed += 1,
            }
        }
        Ok(result)
    }

    pub(super) async fn handle_ls_dir(
        &self,
        path: &Path,
        exist: bool,
        query_params: &HashMap<String, String>,
        head_only: bool,
        user: Option<String>,
        access_paths: AccessPaths,
        res: &mut Response,
    ) -> Result<()> {
        let mut paths = vec![];
        if !head_only && exist {
            paths = match self
                .list_dir(path, path, &access_paths, user.as_deref())
                .await
            {
                Ok(paths) => paths,
                Err(_) => {
                    DuckMediaErrorCode::InternalError.respond(res);
                    return Ok(());
                }
            }
        };
        self.send_index(
            path,
            paths,
            exist,
            query_params,
            head_only,
            user,
            access_paths,
            res,
        )
        .await
    }

    pub(super) async fn handle_search_dir(
        &self,
        path: &Path,
        query_params: &HashMap<String, String>,
        head_only: bool,
        user: Option<String>,
        access_paths: AccessPaths,
        res: &mut Response,
    ) -> Result<()> {
        let mut paths: Vec<PathItem> = vec![];
        let search = query_params
            .get("q")
            .ok_or_else(|| anyhow!("invalid q"))?
            .to_lowercase();
        if search.is_empty() {
            return self
                .handle_ls_dir(path, true, query_params, head_only, user, access_paths, res)
                .await;
        }

        if !head_only {
            let path_buf = path.to_path_buf();
            let hidden = Arc::new(self.args.hidden.to_vec());
            let search = search.clone();
            let prefix = self.relative_parts(path);

            let search_paths = tokio::spawn(collect_dir_entries(
                access_paths.clone(),
                self.running.clone(),
                path_buf,
                hidden,
                self.args.allow_symlink,
                self.args.serve_path.clone(),
                self.args.auth.clone(),
                user.clone(),
                move |x| get_file_name(x.path()).to_lowercase().contains(&search),
            ))
            .await?;

            for search_path in search_paths.into_iter() {
                let Ok(Some(mut item)) = self.to_pathitem(search_path.as_path(), path).await else {
                    continue;
                };
                let Some(access) = self
                    .entry_access(
                        &access_paths,
                        &search_path,
                        &item.name,
                        &prefix,
                        user.as_deref(),
                    )
                    .await
                else {
                    continue;
                };
                self.set_item_access(&mut item, access);
                paths.push(item);
            }
        }
        self.send_index(
            path,
            paths,
            true,
            query_params,
            head_only,
            user,
            access_paths,
            res,
        )
        .await
    }

    pub(super) async fn handle_zip_dir(
        &self,
        path: &Path,
        head_only: bool,
        user: Option<String>,
        access_paths: AccessPaths,
        res: &mut Response,
    ) -> Result<()> {
        let (mut writer, reader) = tokio::io::duplex(BUF_SIZE);
        let filename = try_get_file_name(path)?;
        set_content_disposition(res, false, &format!("{filename}.zip"))?;
        res.headers_mut()
            .insert("content-type", HeaderValue::from_static("application/zip"));
        if head_only {
            return Ok(());
        }
        let path = path.to_owned();
        let hidden = self.args.hidden.clone();
        let running = self.running.clone();
        let compression = self.args.compress.to_compression();
        let follow_symlinks = self.args.allow_symlink;
        let serve_path = self.args.serve_path.clone();
        let auth = self.args.auth.clone();
        tokio::spawn(async move {
            if let Err(e) = zip_dir(
                &mut writer,
                &path,
                access_paths,
                &hidden,
                compression,
                follow_symlinks,
                serve_path,
                auth,
                user,
                running,
            )
            .await
            {
                error!("Failed to zip {}, {e}", path.display());
            }
        });
        let reader_stream = ReaderStream::with_capacity(reader, BUF_SIZE);
        let stream_body = StreamBody::new(
            reader_stream
                .map_ok(Frame::data)
                .map_err(|err| anyhow!("{err}")),
        );
        let boxed_body = stream_body.boxed();
        *res.body_mut() = boxed_body;
        Ok(())
    }

    pub(super) async fn handle_render_index(
        &self,
        path: &Path,
        query_params: &HashMap<String, String>,
        headers: &HeaderMap<HeaderValue>,
        head_only: bool,
        user: Option<String>,
        access_paths: AccessPaths,
        res: &mut Response,
    ) -> Result<()> {
        let index_path = path.join(INDEX_NAME);
        let index_readable = if fs::metadata(&index_path)
            .await
            .ok()
            .map(|v| v.is_file())
            .unwrap_or_default()
        {
            let prefix = self.relative_parts(path);
            let access = access_paths
                .entry_access(INDEX_NAME, &prefix, Some(&self.args.serve_path))
                .await;
            let index_rel = self.relative_parts(&index_path).join("/");
            !access.perm.indexonly()
                && !self.guard_root_contained(&index_path).await
                && self
                    .args
                    .auth
                    .can_access(
                        user.as_deref(),
                        &index_rel,
                        &Method::GET,
                        &self.args.serve_path,
                    )
                    .await
        } else {
            false
        };
        if index_readable {
            self.handle_send_file(&index_path, headers, head_only, res)
                .await?;
        } else if self.args.render_try_index {
            self.handle_ls_dir(path, true, query_params, head_only, user, access_paths, res)
                .await?;
        } else {
            self.handle_not_found(query_params, head_only, res).await?;
        }
        Ok(())
    }

    pub(super) async fn handle_file_json(
        &self,
        path: &Path,
        head_only: bool,
        access_paths: &AccessPaths,
        user: Option<&str>,
        res: &mut Response,
    ) -> Result<()> {
        let mut pathitem = match self.to_pathitem(path, &self.args.serve_path).await? {
            Some(v) => v,
            None => {
                status_not_found(res);
                return Ok(());
            }
        };
        let readwrite = access_paths.perm().readwrite() && self.path_readwrite(path, user).await;
        self.set_item_access(
            &mut pathitem,
            EntryAccess {
                perm: if readwrite {
                    access_paths.perm()
                } else {
                    AccessPerm::ReadOnly
                },
                restricted: false,
            },
        );
        let output = serde_json::to_string_pretty(&pathitem)?;
        res.headers_mut()
            .typed_insert(ContentType::from(mime_guess::mime::APPLICATION_JSON));
        res.headers_mut()
            .typed_insert(ContentLength(output.len() as u64));
        if head_only {
            return Ok(());
        }
        *res.body_mut() = body_full(output);
        Ok(())
    }

    pub(super) async fn handle_render_spa(
        &self,
        path: &Path,
        query_params: &HashMap<String, String>,
        headers: &HeaderMap<HeaderValue>,
        head_only: bool,
        user: Option<String>,
        res: &mut Response,
    ) -> Result<()> {
        if path.extension().is_none() {
            let index_path = self.args.serve_path.join(INDEX_NAME);
            if self
                .args
                .auth
                .can_read(user.as_deref(), INDEX_NAME, &self.args.serve_path)
                .await
                && !self.guard_root_contained(&index_path).await
            {
                self.handle_send_file(&index_path, headers, head_only, res)
                    .await?;
                return Ok(());
            }
        }
        self.handle_not_found(query_params, head_only, res).await?;
        Ok(())
    }

    pub(super) async fn handle_not_found(
        &self,
        query_params: &HashMap<String, String>,
        head_only: bool,
        res: &mut Response,
    ) -> Result<()> {
        if let Some(error_page) = &self.args.error_page {
            if !has_query_flag(query_params, "noscript") {
                self.handle_send_error_page(error_page, head_only, res)
                    .await?;
                *res.status_mut() = StatusCode::NOT_FOUND;
                return Ok(());
            }
        }
        status_not_found(res);
        Ok(())
    }

    pub(super) async fn handle_send_error_page(
        &self,
        path: &Path,
        head_only: bool,
        res: &mut Response,
    ) -> Result<()> {
        let html = fs::read_to_string(path).await?;
        let output = self.render_html(&html);
        res.headers_mut()
            .typed_insert(ContentType::from(mime_guess::mime::TEXT_HTML_UTF_8));
        res.headers_mut()
            .typed_insert(ContentLength(output.len() as u64));
        res.headers_mut()
            .typed_insert(CacheControl::new().with_no_cache());
        res.headers_mut().insert(
            "x-content-type-options",
            HeaderValue::from_static("nosniff"),
        );
        if head_only {
            return Ok(());
        }
        *res.body_mut() = body_full(output);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_index(
        &self,
        path: &Path,
        mut paths: Vec<PathItem>,
        exist: bool,
        query_params: &HashMap<String, String>,
        head_only: bool,
        user: Option<String>,
        access_paths: AccessPaths,
        res: &mut Response,
    ) -> Result<()> {
        if let Some(sort) = query_params.get("sort") {
            if sort == "name" {
                paths.sort_by(|v1, v2| v1.sort_by_name(v2))
            } else if sort == "mtime" {
                paths.sort_by(|v1, v2| v1.sort_by_mtime(v2))
            } else if sort == "size" {
                paths.sort_by(|v1, v2| v1.sort_by_size(v2))
            }
            if query_params
                .get("order")
                .map(|v| v == "desc")
                .unwrap_or_default()
            {
                paths.reverse();
                // keep directories grouped on top, in reverse order within the group
                paths.sort_by_key(|v| !v.path_type.is_dir());
            }
        } else {
            paths.sort_by(|v1, v2| v1.sort_by_name(v2))
        }
        if has_query_flag(query_params, "simple") {
            let output = paths
                .into_iter()
                .map(|v| {
                    let displayname = escape_str_pcdata(&v.name);
                    if v.is_dir() {
                        format!("{}/\n", displayname)
                    } else {
                        format!("{}\n", displayname)
                    }
                })
                .collect::<Vec<String>>()
                .join("");
            res.headers_mut()
                .typed_insert(ContentType::from(mime_guess::mime::TEXT_HTML_UTF_8));
            res.headers_mut()
                .typed_insert(ContentLength(output.len() as u64));
            *res.body_mut() = body_full(output);
            if head_only {
                return Ok(());
            }
            return Ok(());
        }
        let href = format!(
            "/{}",
            normalize_path(path.strip_prefix(&self.args.serve_path)?)
        );
        let readwrite =
            access_paths.perm().readwrite() && self.path_readwrite(path, user.as_deref()).await;
        let data = IndexData {
            kind: DataKind::Index,
            href,
            uri_prefix: self.args.uri_prefix.clone(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            allow_upload: self.args.allow_upload && readwrite,
            allow_delete: self.args.allow_delete && readwrite,
            allow_search: self.args.allow_search,
            allow_archive: self.args.allow_archive,
            allow_media: self.args.media.allow_media,
            dir_exists: exist,
            auth: self.args.auth.has_users(),
            user,
            paths,
        };
        let output = if has_query_flag(query_params, "json") {
            res.headers_mut()
                .typed_insert(ContentType::from(mime_guess::mime::APPLICATION_JSON));
            serde_json::to_string_pretty(&data)?
        } else if has_query_flag(query_params, "noscript") {
            res.headers_mut()
                .typed_insert(ContentType::from(mime_guess::mime::TEXT_HTML_UTF_8));
            generate_noscript_html(&data)?
        } else {
            res.headers_mut()
                .typed_insert(ContentType::from(mime_guess::mime::TEXT_HTML_UTF_8));

            let index_data = STANDARD.encode(serde_json::to_string(&data)?);
            self.render_html(&self.html)
                .replace("__INDEX_DATA__", &index_data)
        };
        res.headers_mut()
            .typed_insert(ContentLength(output.len() as u64));
        res.headers_mut()
            .typed_insert(CacheControl::new().with_no_cache());
        res.headers_mut().insert(
            "x-content-type-options",
            HeaderValue::from_static("nosniff"),
        );
        if head_only {
            return Ok(());
        }
        *res.body_mut() = body_full(output);
        Ok(())
    }
}
