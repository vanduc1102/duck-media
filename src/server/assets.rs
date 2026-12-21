use super::*;

impl Server {
    pub(super) async fn handle_internal(
        &self,
        req_path: &str,
        head_only: bool,
        headers: &HeaderMap<HeaderValue>,
        res: &mut Response,
    ) -> Result<bool> {
        if let Some(name) = req_path.strip_prefix(&self.assets_prefix) {
            match self.args.assets.as_ref() {
                Some(assets_path) => {
                    let path = match join_within(assets_path, name) {
                        Some(path) => path,
                        None => {
                            status_not_found(res);
                            return Ok(true);
                        }
                    };
                    if path.exists() {
                        self.handle_send_file(&path, headers, head_only, res)
                            .await?;
                    } else {
                        status_not_found(res);
                        return Ok(true);
                    }
                }
                None => match name {
                    "index.js" => {
                        res.headers_mut().insert(
                            "content-type",
                            HeaderValue::from_static("application/javascript; charset=UTF-8"),
                        );
                        res.headers_mut()
                            .typed_insert(ContentLength(INDEX_JS.len() as u64));
                        if !head_only {
                            *res.body_mut() = body_full(INDEX_JS);
                        }
                    }
                    "index.css" => {
                        res.headers_mut().insert(
                            "content-type",
                            HeaderValue::from_static("text/css; charset=UTF-8"),
                        );
                        res.headers_mut()
                            .typed_insert(ContentLength(INDEX_CSS.len() as u64));
                        if !head_only {
                            *res.body_mut() = body_full(INDEX_CSS);
                        }
                    }
                    "bootstrap.min.css" => {
                        res.headers_mut().insert(
                            "content-type",
                            HeaderValue::from_static("text/css; charset=UTF-8"),
                        );
                        res.headers_mut()
                            .typed_insert(ContentLength(BOOTSTRAP_CSS.len() as u64));
                        if !head_only {
                            *res.body_mut() = body_full(BOOTSTRAP_CSS);
                        }
                    }
                    "bootstrap.bundle.min.js" => {
                        res.headers_mut().insert(
                            "content-type",
                            HeaderValue::from_static("application/javascript; charset=UTF-8"),
                        );
                        res.headers_mut()
                            .typed_insert(ContentLength(BOOTSTRAP_JS.len() as u64));
                        if !head_only {
                            *res.body_mut() = body_full(BOOTSTRAP_JS);
                        }
                    }
                    "favicon.ico" => {
                        res.headers_mut()
                            .insert("content-type", HeaderValue::from_static("image/x-icon"));
                        res.headers_mut()
                            .typed_insert(ContentLength(FAVICON_ICO.len() as u64));
                        if !head_only {
                            *res.body_mut() = body_full(FAVICON_ICO);
                        }
                    }
                    "favicon.svg" => {
                        res.headers_mut()
                            .insert("content-type", HeaderValue::from_static("image/svg+xml"));
                        res.headers_mut()
                            .typed_insert(ContentLength(FAVICON_SVG.len() as u64));
                        if !head_only {
                            *res.body_mut() = body_full(FAVICON_SVG);
                        }
                    }
                    "apple-touch-icon.png" => {
                        res.headers_mut()
                            .insert("content-type", HeaderValue::from_static("image/png"));
                        res.headers_mut()
                            .typed_insert(ContentLength(APPLE_TOUCH_ICON.len() as u64));
                        if !head_only {
                            *res.body_mut() = body_full(APPLE_TOUCH_ICON);
                        }
                    }
                    _ => {
                        status_not_found(res);
                    }
                },
            }
            res.headers_mut()
                .insert("cache-control", HeaderValue::from_static("no-cache"));
            res.headers_mut().insert(
                "x-content-type-options",
                HeaderValue::from_static("nosniff"),
            );
            Ok(true)
        } else if req_path == HEALTH_CHECK_PATH {
            res.headers_mut()
                .typed_insert(ContentType::from(mime_guess::mime::APPLICATION_JSON));
            let body = r#"{"status":"OK"}"#;
            res.headers_mut()
                .typed_insert(ContentLength(body.len() as u64));
            if !head_only {
                *res.body_mut() = body_full(body);
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }
}
