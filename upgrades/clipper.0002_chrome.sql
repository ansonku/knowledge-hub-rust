INSERT INTO allauth_idp_oidc_client (id, name, secret, scopes, type, grant_types, redirect_uris, cors_origins, response_types, skip_consent, created_at, default_scopes, allow_uri_wildcards)
  VALUES ('chrome-clipper', 'Chrome', '!' || left(translate(encode(sha256(gen_random_uuid()::text::bytea), 'base64'), '+/=', 'abc'), 40), 'clip', 'public',
          E'authorization_code\nrefresh_token', 'https://mbnlgpdmielkeelgephcgpcipgjkhaeb.chromiumapp.org/', '', 'code', false, now(), 'clip', false)
  ON CONFLICT (id) DO UPDATE SET name = excluded.name, type = excluded.type, secret = excluded.secret, scopes = excluded.scopes, default_scopes = excluded.default_scopes,
    grant_types = excluded.grant_types, response_types = excluded.response_types, redirect_uris = excluded.redirect_uris;
