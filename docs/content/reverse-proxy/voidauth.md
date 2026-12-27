---
title: VoidAuth
description: Signing in to SealSkin with VoidAuth over OpenID Connect.
---

Run with VoidAuth 1.19.6, whose `APP_URL` is its own address, here
`https://auth.example.com`. A path of another name works too
(`https://example.com/auth`); the proxy passes it on unstripped.

Declare the client in VoidAuth's environment, or add the same under
**OIDC Apps**:

```
OIDC_sealskin_CLIENT_DISPLAY_NAME=SealSkin
OIDC_sealskin_CLIENT_SECRET=<a long random secret>
OIDC_sealskin_CLIENT_REDIRECT_URLS=https://sealskin.example.com/api/auth/oidc/callback
OIDC_sealskin_CLIENT_POST_LOGOUT_URLS=https://sealskin.example.com/
OIDC_sealskin_CLIENT_GRANT_TYPES=authorization_code,refresh_token
OIDC_sealskin_CLIENT_SKIP_CONSENT=true
```

```
SEALSKIN_OIDC_ISSUER=https://auth.example.com/oidc
SEALSKIN_OIDC_CLIENT_ID=sealskin
SEALSKIN_OIDC_CLIENT_SECRET=<the client secret>
SEALSKIN_OIDC_SCOPES=openid profile email groups offline_access
SEALSKIN_OIDC_CONSENT=true
SEALSKIN_SSO_ADMIN_GROUP=sealskin-admins
```

The user is `preferred_username`, the VoidAuth user name, and `groups` lists
the names of the user's groups there.

With `SEALSKIN_OIDC_CONSENT=true` VoidAuth shows its consent page at every
sign-in and gives a refresh token, with which SealSkin takes changes to the
user's groups within a minute or so of use. Without it there is no consent
page and no refresh token: the sign-in ends after an hour, and groups are read
again at the next one.
