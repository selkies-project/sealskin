"""Pydantic models for API payloads and on-disk records."""

from __future__ import annotations

import re
import uuid
from typing import Annotated, Any, Literal

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator


class GPUInfo(BaseModel):
    """A GPU exposed to sessions, with its model when the node can name it."""

    device: str
    driver: str
    model: str | None = None


class Application(BaseModel):
    """Application summary shown to end users."""

    id: str
    name: str
    logo: str
    home_directories: bool
    nvidia_support: bool
    dri3_support: bool
    url_support: bool
    extensions: list[str]
    is_meta_app: bool = False
    type: str = ""


class LaunchProgress(BaseModel):
    """Where a launch is (see `app.progress`).

    Attributes:
        stage: The stage the launch reached.
        detail: What the stage is about: `node` or `image`.
        elapsed: Seconds since the launch began.
        session_url: Path the session opens at, once `stage` is `ready`.
        session_id: Its id, once `stage` is `ready`.
        error: Why it failed, once `stage` is `failed`.
    """

    stage: str
    detail: dict[str, Any] = {}
    elapsed: float = 0
    session_url: str | None = None
    session_id: str | None = None
    error: str | None = None


class LaunchRequestSimple(BaseModel):
    """Launch an application with no context."""

    application_id: str
    home_name: str | None = None
    language: str | None = None
    timezone: str | None = None
    selected_gpu: str | None = None
    launch_in_room_mode: bool = False
    wayland_mode: bool = True
    #: Id of the VPN profile the session's traffic leaves through, and of its endpoint (see `app.vpn`).
    vpn: str | None = None
    vpn_endpoint: str | None = None


class LaunchRequestURL(BaseModel):
    """Launch an application and open a URL in it.

    The address is `http`, `https`, or `ftp`, or a `magnet` link, without
    spaces: it reaches the application's command line, so nothing shaped
    like an option is taken.
    """

    url: str = Field(max_length=8192, pattern=r"^(?:(?:https?|ftp)://|magnet:\?)[^\s\x00-\x1f\x7f]+$")
    application_id: str
    home_name: str | None = None
    language: str | None = None
    timezone: str | None = None
    selected_gpu: str | None = None
    launch_in_room_mode: bool = False
    wayland_mode: bool = True
    #: Id of the VPN profile the session's traffic leaves through, and of its endpoint (see `app.vpn`).
    vpn: str | None = None
    vpn_endpoint: str | None = None


class LaunchRequestFile(BaseModel):
    """Launch an application with an uploaded file."""

    application_id: str
    filename: str
    upload_id: str
    total_chunks: int
    open_file_on_launch: bool = True
    home_name: str | None = None
    language: str | None = None
    timezone: str | None = None
    selected_gpu: str | None = None
    launch_in_room_mode: bool = False
    wayland_mode: bool = True
    #: Id of the VPN profile the session's traffic leaves through, and of its endpoint (see `app.vpn`).
    vpn: str | None = None
    vpn_endpoint: str | None = None


class LaunchResponse(BaseModel):
    """Result of a successful launch."""

    session_url: str
    session_id: str


class HandshakeInitiateRequest(BaseModel):
    """First E2EE handshake step of a version 2 client (`app.e2ee`); a version 1 client sends no body.

    Attributes:
        client_random: The client's 32 random bytes, base64.
        kem: The key encapsulation mechanisms the client can use, `ML-KEM-768` the one the
            server knows.
    """

    client_random: str | None = Field(default=None, min_length=44, max_length=44)
    kem: list[Annotated[str, Field(max_length=32)]] = Field(default_factory=list, max_length=8)


class HandshakeInitiateResponse(BaseModel):
    """First E2EE handshake step: a signed nonce; for a version 2 client also its handshake.

    Attributes:
        nonce: The nonce, base64.
        signature: Its RSA-PSS (SHA-256) signature, base64.
        handshake_id: The handshake the exchange names, for a version 2 client.
        kem_public_key: The handshake's ML-KEM-768 public key, raw and base64, when the client
            offered ML-KEM-768.
    """

    nonce: str
    signature: str
    handshake_id: str | None = None
    kem_public_key: str | None = None


class HandshakeExchangeRequest(BaseModel):
    """Second E2EE handshake step: the client's wrapped secret, and for version 2 its handshake.

    RSA-OAEP of a 32-byte secret is one modulus long, 684 Base64 characters for a
    4096-bit key, so 1024 bounds every key the server may hold; an ML-KEM-768
    ciphertext is 1088 bytes, 1452 Base64 characters.

    Attributes:
        encrypted_session_key: The RSA-OAEP (SHA-256) ciphertext: of the session's AES key in
            version 1, of the client's 32-byte secret in version 2.
        handshake_id: The handshake the initiate gave a version 2 client.
        kem_ciphertext: The client's ML-KEM-768 ciphertext, when the handshake took ML-KEM-768.
    """

    encrypted_session_key: str = Field(max_length=1024)
    handshake_id: str | None = Field(default=None, max_length=24)
    kem_ciphertext: str | None = Field(default=None, max_length=1452)


class HandshakeExchangeResponse(BaseModel):
    """The established E2EE session.

    Attributes:
        session_id: Its identifier.
        confirm: For version 2, the HMAC-SHA256 the client checks to know the server holds the
            same key, base64.
    """

    session_id: str
    confirm: str | None = None


class SignInConfig(BaseModel):
    """The sign-ins the web app offers; `auto` names the provider a signed-out browser is sent to at once."""

    oidc: bool
    saml: bool
    proxy: bool = False
    root: bool = True
    key: bool = True
    auto: str = ""


PROJECT_URL = "https://github.com/selkies-project/sealskin"
WALLPAPER_FITS = ("cover", "contain", "stretch", "center")
#: The companion apps as they name themselves to the server, and `other` for anything else.
APP_KEY_CLIENTS = ("chrome", "firefox", "android", "ios", "other")
#: Where each companion app is had, by default: the official stores.
APP_STORE_URLS = {
    "chrome": "https://chromewebstore.google.com/detail/sealskin-isolation/lclgfmnljgacfdpmmmjmfpdelndbbfhk",
    "firefox": "https://addons.mozilla.org/en-US/firefox/addon/sealskin-isolation/",
    "android": "https://play.google.com/store/apps/details?id=io.linuxserver.sealskin",
    "ios": "https://apps.apple.com/us/app/sealskin/id6758210210",
}


class BrandLink(BaseModel):
    """A link the home page shows beside the applications.

    Attributes:
        name: The tile's label.
        url: Where it leads, `http` or `https`.
        icon: Font Awesome classes such as `fa-book` or `fab fa-github`, an `https` image address, or empty for a link icon.
        open: `tab` opens the address in a new tab, `isolated` in a session of an application the user picks.
    """

    name: str = Field(min_length=1, max_length=60)
    url: str = Field(max_length=2000, pattern=r"^https?://\S+$")
    icon: str = Field(default="", max_length=300)
    open: str = Field(default="tab", pattern=r"^(tab|isolated)$")

    @field_validator("icon")
    @classmethod
    def _icon_shape(cls, value: str) -> str:
        """Keep an icon to Font Awesome classes or an `https` image."""
        value = " ".join(value.split())
        if value and not (re.fullmatch(r"(fa[sbrl]? )?fa-[a-z0-9-]+", value) or value.startswith("https://")):
            raise ValueError("An icon is a Font Awesome class or an https address.")
        return value


class BrandApp(BaseModel):
    """Where one of the companion apps is had, as the sign-in page and the application keys section link to it.

    Attributes:
        client: `chrome`, `firefox`, `android`, or `ios`.
        url: The address of the app, `http` or `https`; the official store by default.
        enabled: Whether the link is shown at all.
    """

    client: str = Field(pattern=r"^(chrome|firefox|android|ios)$")
    url: str = Field(default="", max_length=2000, pattern=r"^(https?://\S+)?$")
    enabled: bool = True


def default_brand_apps() -> list[BrandApp]:
    """Return the links to the official stores, every app shown."""
    return [BrandApp(client=client, url=url) for client, url in APP_STORE_URLS.items()]


class BrandVariant(BaseModel):
    """A brand of its own for some of a deployment: the users who arrive at certain host names, or are in certain groups.

    Attributes:
        id: Its name in the record and in its pictures' file names.
        label: What the administrator calls it.
        hosts: Host names the web app is reached at under this brand, without a port; `*.example.org` takes every name under one.
        groups: Groups whose signed-in members see this brand at any host name.
        name: The product name.
        logo_link: Where the logo leads; empty for nowhere.
        accent: The accent color as `#rrggbb`, or empty for the default violet.
        wallpaper_fit: How the wallpaper sits on the home page.
        wallpaper_blur: Pixels of blur over the wallpaper.
        wallpaper_dim: Percent the wallpaper is darkened.
        wallpaper_forced: Every user sees the wallpaper, and the page's own choice of background is withheld.
        links: Links the built-in home page shows beside the applications.
    """

    id: str = Field(pattern=r"^[A-Za-z0-9_-]{1,32}$")
    label: str = Field(min_length=1, max_length=60)
    hosts: list[str] = Field(default_factory=list, max_length=20)
    groups: list[str] = Field(default_factory=list, max_length=50)
    name: str = Field(default="SealSkin", min_length=1, max_length=60)
    logo_link: str = Field(default="", max_length=2000, pattern=r"^(https?://\S+)?$")
    accent: str = Field(default="", pattern=r"^(#[0-9a-fA-F]{6})?$")
    wallpaper_fit: str = Field(default="cover", pattern=r"^(cover|contain|stretch|center)$")
    wallpaper_blur: int = Field(default=0, ge=0, le=24)
    wallpaper_dim: int = Field(default=30, ge=0, le=90)
    wallpaper_forced: bool = False
    links: list[BrandLink] = Field(default_factory=list, max_length=40)

    @field_validator("hosts")
    @classmethod
    def _host_names(cls, value: list[str]) -> list[str]:
        """Keep host names lower case, without a port, each a name or `*.` and a name."""
        hosts = list(dict.fromkeys(host.strip().lower() for host in value if host.strip()))
        if not all(re.fullmatch(r"(\*\.)?[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?", host) for host in hosts):
            raise ValueError("A host name is written as portal.example.org or *.example.org, without a port.")
        return hosts

    @field_validator("groups")
    @classmethod
    def _group_names(cls, value: list[str]) -> list[str]:
        """Trim the group names and leave out the empty."""
        return list(dict.fromkeys(group.strip() for group in value if group.strip()))


class Branding(BaseModel):
    """The brand the web app wears, as `branding/branding.yml` keeps it.

    Attributes:
        name: The product name, which stands wherever the interface would say SealSkin.
        logo_link: Where the logo leads; empty for nowhere.
        accent: The accent color as `#rrggbb`, or empty for the default violet.
        apps: Where the companion apps are had, one entry per client, shown on the sign-in page and with the application keys.
        wallpaper_fit: How the wallpaper sits on the home page.
        wallpaper_blur: Pixels of blur over the wallpaper.
        wallpaper_dim: Percent the wallpaper is darkened.
        wallpaper_forced: Every user sees the wallpaper, and the page's own customization is withheld.
        links: Links the home page shows beside the applications.
        variants: Brands of their own for certain host names or groups; the first that matches a request is worn, this one otherwise.
    """

    name: str = Field(default="SealSkin", min_length=1, max_length=60)
    logo_link: str = Field(default=PROJECT_URL, max_length=2000)
    accent: str = Field(default="", pattern=r"^(#[0-9a-fA-F]{6})?$")
    apps: list[BrandApp] = Field(default_factory=default_brand_apps, max_length=4)
    wallpaper_fit: str = Field(default="cover", pattern=r"^(cover|contain|stretch|center)$")
    wallpaper_blur: int = Field(default=0, ge=0, le=24)
    wallpaper_dim: int = Field(default=30, ge=0, le=90)
    wallpaper_forced: bool = False
    links: list[BrandLink] = Field(default_factory=list, max_length=40)
    variants: list[BrandVariant] = Field(default_factory=list, max_length=20)

    @field_validator("variants")
    @classmethod
    def _every_variant_once(cls, value: list[BrandVariant]) -> list[BrandVariant]:
        """Refuse two variants of one id."""
        if len({variant.id for variant in value}) != len(value):
            raise ValueError("Every brand has its own id.")
        return value

    @field_validator("name", "logo_link")
    @classmethod
    def _stripped(cls, value: str) -> str:
        """Trim the text fields."""
        return value.strip()

    @field_validator("logo_link")
    @classmethod
    def _link_shape(cls, value: str) -> str:
        """Allow an `http` or `https` address, or none."""
        if value and not re.fullmatch(r"https?://\S+", value):
            raise ValueError("The logo's link is an http or https address, or empty.")
        return value

    @field_validator("apps")
    @classmethod
    def _every_app_once(cls, value: list[BrandApp]) -> list[BrandApp]:
        """Keep one entry per client, in the stores' order, the official address standing in for an empty one."""
        given = {app.client: app for app in value}
        return [
            BrandApp(client=client, url=given[client].url or url, enabled=given[client].enabled) if client in given else BrandApp(client=client, url=url)
            for client, url in APP_STORE_URLS.items()
        ]


class BrandLinkView(BrandLink):
    """A home link as the pages read it.

    Attributes:
        image: Where the pages load an `https` icon from, on this server; empty for a Font Awesome icon.
    """

    image: str = ""


class BrandImage(BaseModel):
    """An uploaded brand picture as the pages address it."""

    url: str
    width: int
    height: int
    type: str


class BrandingView(Branding):
    """A brand with its pictures, as `GET /api/branding` returns the one a request wears.

    Attributes:
        id: The variant's id; empty for the brand every request wears that no variant matches.
        label: The variant's label.
        hosts: The host names the variant is for.
        groups: The groups the variant is for.
    """

    id: str = ""
    label: str = ""
    hosts: list[str] = []
    groups: list[str] = []

    links: list[BrandLinkView] = Field(default_factory=list, max_length=40)
    logo: BrandImage | None = None
    wallpaper: BrandImage | None = None
    is_default: bool = True


class BrandImageUpload(BaseModel):
    """A brand picture, base64 encoded, as the dashboard uploads it."""

    data: str = Field(max_length=12_000_000)


class SignInRegistrationRequest(BaseModel):
    """The grant of a finished identity provider flow."""

    grant: str = Field(max_length=128)


class KeySignInRequest(BaseModel):
    """An application key offered at the web app's sign-in page, which only the built-in administrator's open."""

    key: str = Field(max_length=512)


class ApplicationKey(BaseModel):
    """A key as its user and the dashboard see it; `state` is `active`, `dormant`, or `expired`."""

    id: str
    name: str
    created: float
    expires: float | None = None
    last_used: float | None = None
    client: str = ""
    state: str = "active"


class ApplicationKeyPolicy(BaseModel):
    """What the settings let a user do with keys.

    Attributes:
        allowed: The user may make and use keys.
        clients: The companion apps that may use them (see `APP_KEY_CLIENTS`).
        max_days: The longest a key may live; negative for no limit.
        dormant_hours: Hours after the last web sign-in at which keys sleep; negative for never.
        follow_sign_in: Keys sleep as soon as the web sign-in has ended.
        web_sign_in: When the user last signed in on the web (`at`) and until when (`until`).
    """

    allowed: bool = True
    clients: list[str] = []
    max_days: float = -1
    dormant_hours: float = -1
    follow_sign_in: bool = False
    web_sign_in: dict[str, float] | None = None


class ApplicationKeyList(BaseModel):
    """A user's keys with the policy they are under."""

    keys: list[ApplicationKey]
    policy: ApplicationKeyPolicy


class ApplicationKeyCreateRequest(BaseModel):
    """A key to make: what to call it and, within the policy, how many days it lives (`None` for the longest allowed)."""

    name: str = Field(min_length=1, max_length=60)
    days: float | None = Field(default=None, gt=0, le=36500)


class ApplicationKeyCreated(BaseModel):
    """A made key: its text, shown this once, and its record."""

    key: str
    record: ApplicationKey


class SignInRegistration(BaseModel):
    """A started web sign-in; `expires` is empty for a root sign-in, which has no end of its own."""

    username: str
    via: str
    expires: float | None = None


class EncryptedPayload(BaseModel):
    """AES-GCM envelope used for every encrypted request and response."""

    iv: str
    ciphertext: str


class AppStore(BaseModel):
    """A remote application catalogue."""

    name: str
    url: str


class AvailableAppProviderConfig(BaseModel):
    """Provider configuration of an app as published by a store."""

    image: str
    port: int
    nvidia_support: bool
    dri3_support: bool
    type: str
    url_support: bool
    open_support: bool
    extensions: list[str]
    autostart: bool | None = False
    custom_autostart_script_b64: str | None = None
    custom_autostart_wayland_script_b64: str | None = None
    docker_overrides: dict[str, Any] | None = None


class AvailableApp(BaseModel):
    """An app as published by a store."""

    id: str
    name: str
    logo: str
    url: str
    provider: str
    provider_config: AvailableAppProviderConfig


class EnvVar(BaseModel):
    """A single environment variable override."""

    name: str
    value: str


class InstalledAppProviderConfig(AvailableAppProviderConfig):
    """Provider configuration of an installed app, with admin env overrides."""

    env: list[EnvVar] | None = []


class InstalledApp(BaseModel):
    """A fully resolved installed application.

    This is the shape the API exposes and the launch logic consumes. On disk
    the app is stored as an `InstalledAppRecord`.
    """

    id: str = Field(default_factory=lambda: str(uuid.uuid4()))
    name: str
    logo: str
    url: str
    source: str
    source_app_id: str
    provider: str
    home_directories: bool
    users: list[str]
    groups: list[str]
    provider_config: InstalledAppProviderConfig
    auto_update: bool = True
    app_template: str
    browser_policy: str | None = None
    is_meta_app: bool = False
    base_app_id: str | None = None
    home_template_name: str | None = None


#: Fields of `InstalledApp` that belong to the record itself rather
#: than to the store entry. Everything else is derived from the store and only
#: stored when the administrator changed it.
RECORD_FIELDS: tuple[str, ...] = (
    "id",
    "source",
    "source_app_id",
    "app_template",
    "browser_policy",
    "users",
    "groups",
    "auto_update",
    "home_directories",
    "is_meta_app",
    "base_app_id",
    "home_template_name",
)


class InstalledAppRecord(BaseModel):
    """On-disk representation of an installed application.

    The record references the store entry (`source` and `source_app_id`)
    and keeps only the fields the administrator changed under `overrides`.
    The effective `InstalledApp` is the store entry deep-merged with
    `overrides`; see `config_store.resolve_app`.
    """

    model_config = ConfigDict(extra="ignore")

    id: str = Field(default_factory=lambda: str(uuid.uuid4()))
    source: str
    source_app_id: str
    app_template: str = "Default"
    browser_policy: str | None = None
    users: list[str] = Field(default_factory=list)
    groups: list[str] = Field(default_factory=list)
    auto_update: bool = True
    home_directories: bool = True
    is_meta_app: bool = False
    base_app_id: str | None = None
    home_template_name: str | None = None
    overrides: dict[str, Any] = Field(default_factory=dict)


class InstalledAppWithStatus(InstalledApp):
    """Installed app plus image status for the admin UI; `baked` says the app is baked from a Bakery recipe, `held_by` names the apps built on it that keep it from being deleted."""

    image_sha: str | None = None
    last_checked_at: float | None = None
    baked: bool = False
    held_by: list[str] = []
    pull_status: str | None = None


class ImageUpdateCheckResponse(BaseModel):
    """Result of comparing the local image with the registry."""

    current_sha: str | None
    update_available: bool


class ImagePullResponse(BaseModel):
    """Result of pulling an image."""

    status: str
    new_sha: str | None


#: The limits of `UserSettings` an application template may set for the sessions of its applications.
TEMPLATE_LIMITS = ("session_hours", "session_idle_minutes")


class AppTemplate(BaseModel):
    """An application template: a named set of environment variables, and limits for its sessions.

    A limit the template sets applies to a session showing one of its
    applications in place of the user's effective one, as the template stood
    when the application's container started (see `quota`); `None` leaves it
    to the user's settings and groups. Only an administrator sets or changes
    the limits.

    Attributes:
        name: The template's name.
        settings: Variables of the session container, and the run options under `DOCKER_*` and `KUBERNETES_*`.
        session_hours: Hours a session may run; negative for no limit.
        session_idle_minutes: Minutes a session may run with no page connected to it; negative for no limit.
    """

    name: str
    settings: dict[str, Any]
    session_hours: float | None = None
    session_idle_minutes: float | None = None


class TemplateSchemaOption(BaseModel):
    """One choice of a `select` template setting."""

    value: str
    label: str | None = None
    label_key: str | None = None


class TemplateSchemaSection(BaseModel):
    """One card of the template editor, in the order the editor shows them."""

    id: str
    icon: str = ""


class TemplateSchemaSetting(BaseModel):
    """Definition of one environment variable editable in templates."""

    name: str
    category: str
    section: str = ""
    group: str = ""
    type: str
    default: str = ""
    docker: bool = False
    options: list[TemplateSchemaOption] | None = None

    @field_validator("default", mode="before")
    @classmethod
    def _stringify_default(cls, value: Any) -> str:
        """Coerce YAML scalars (bools, ints) to the string the editor expects."""
        if value is None:
            return ""
        if isinstance(value, bool):
            return "true" if value else "false"
        return str(value)


class TemplateSchemaResponse(BaseModel):
    """Payload of `GET /api/ui/template_schema`."""

    sections: list[TemplateSchemaSection] = []
    settings: list[TemplateSchemaSetting]


class UiManifest(BaseModel):
    """Payload of `GET /api/ui/version`."""

    version: str
    bridge: int


class UserSettings(BaseModel):
    """A user's own settings, and the form of the settings a request runs under.

    Attributes:
        active: The account may sign in.
        group: The first of `groups`, as older clients read it; `default` for a user in none.
        groups: Groups the user is in.
        admin: The user administers the server.
        persistent_storage: The user has home directories.
        public_sharing: The user may share files by public link.
        harden_container: Sessions run with the container hardening.
        harden_openbox: Sessions run with the desktop hardening.
        edit_templates: The user may edit app templates.
        gpu: Sessions may use a GPU.
        gpu_share: Sessions may use a GPU other sessions use; off gives each a GPU of its own.
        home_migration: The user may move their home directories between nodes.
        storage_limit: Gigabytes of storage per node; negative for no limit.
        session_limit: Sessions at once, on all nodes; negative for no limit.
        session_cpus: CPUs per session; negative for no limit.
        session_memory_mb: Megabytes of memory per session; negative for no limit.
        session_hours: Hours a session may run; negative for no limit.
        session_idle_minutes: Minutes a session may run with no page connected to it; negative for no limit.
        allowance_hours: Weighted session hours per `allowance_period`; negative for no limit.
        allowance_period: `day`, `week`, or `month`.
        pools: Restricted pools open to the user.
        pools_denied: Pools closed to the user.
        proot_catalog: Id of the PRoot Apps catalog the user's sessions install from, or `None`.
        collaboration_profile: Id of the collaboration profile the user's rooms run under, or `None`.
        vpn: Sessions may leave through a VPN profile open to the user.
        application_keys: The user may make and use application keys for the companion apps.
        application_key_clients: The companion apps that may use them (see `APP_KEY_CLIENTS`).
        application_key_days: Longest a key lives, in days; negative for no expiry.
        application_key_dormant_hours: Hours after the user's last web sign-in at which keys sleep; negative for never.
        application_key_follow_sign_in: Keys sleep as soon as the user's web sign-in has ended.
        dashboard_customize: The user may rearrange their home page and add to it.
        dashboard_links: The user may put links of their own on it.
        dashboard_feeds: The user may put feeds and calendars of their own on it, which the server fetches.
        provider_groups: Groups the identity provider named at the last sign-in.
        approved: False for a user a sign-in created who waits for an administrator; the server keeps it.
    """

    active: bool = True
    group: str = "default"
    groups: list[str] = []
    admin: bool = False
    persistent_storage: bool = True
    public_sharing: bool = False
    harden_container: bool = False
    harden_openbox: bool = False
    edit_templates: bool = False
    gpu: bool = True
    gpu_share: bool = True
    home_migration: bool = True
    storage_limit: int = -1
    session_limit: int = -1
    session_cpus: float = -1
    session_memory_mb: int = -1
    session_hours: float = -1
    session_idle_minutes: float = -1
    allowance_hours: float = -1
    allowance_period: str = Field(default="month", pattern=r"^(day|week|month)$")
    pools: list[str] = []
    pools_denied: list[str] = []
    proot_catalog: str | None = None
    collaboration_profile: str | None = None
    vpn: bool = True
    application_keys: bool = True
    application_key_clients: list[str] = list(APP_KEY_CLIENTS)
    application_key_days: float = -1
    application_key_dormant_hours: float = -1
    application_key_follow_sign_in: bool = False
    dashboard_customize: bool = True
    dashboard_links: bool = True
    dashboard_feeds: bool = True
    provider_groups: list[str] = []
    approved: bool = True


class GroupSettings(BaseModel):
    """What a group sets for its members; a setting left out is not the group's to decide.

    Where the groups of a user disagree, the restricting value of a switch
    wins and the smallest limit does (see `user_manager.get_effective_settings`).

    Attributes:
        proot_catalog: Id of the PRoot Apps catalog the members' sessions install from.
        collaboration_profile: Id of the collaboration profile the members' rooms run under.
        sso_groups: Identity provider groups whose members are in this group.
    """

    active: bool | None = None
    admin: bool | None = None
    persistent_storage: bool | None = None
    public_sharing: bool | None = None
    harden_container: bool | None = None
    harden_openbox: bool | None = None
    edit_templates: bool | None = None
    gpu: bool | None = None
    gpu_share: bool | None = None
    home_migration: bool | None = None
    storage_limit: int | None = None
    session_limit: int | None = None
    session_cpus: float | None = None
    session_memory_mb: int | None = None
    session_hours: float | None = None
    session_idle_minutes: float | None = None
    allowance_hours: float | None = None
    allowance_period: str | None = Field(default=None, pattern=r"^(day|week|month)$")
    pools: list[str] = []
    pools_denied: list[str] = []
    proot_catalog: str | None = None
    collaboration_profile: str | None = None
    vpn: bool | None = None
    application_keys: bool | None = None
    application_key_clients: list[str] | None = None
    application_key_days: float | None = None
    application_key_dormant_hours: float | None = None
    application_key_follow_sign_in: bool | None = None
    dashboard_customize: bool | None = None
    dashboard_links: bool | None = None
    dashboard_feeds: bool | None = None
    sso_groups: list[str] = []


class AdminStatusResponse(BaseModel):
    """Status payload returned to every authenticated user; `held` marks one who waits for an administrator.

    `via` is `key` for a key-file client, `app_key` for a companion app with an
    application key, else how the web sign-in happened: `root`, `oidc`, `saml`,
    or `proxy`.
    """

    is_admin: bool
    held: bool = False
    username: str
    settings: UserSettings
    via: str = "key"
    #: Whether this node takes key-file clients (`legacy_auth`), which decides what the dashboard offers.
    key_files: bool = True
    sign_out_url: str = ""
    session_domain: str = ""
    session_isolation: bool = True
    clustered: bool = False
    node_id: str = ""
    allowance: dict[str, Any] | None = None
    provider_groups: list[str] = []
    expires: float | None = None
    storage_used: int | None = None
    gpus: list[GPUInfo] = []
    vpns: list[VpnChoice] = []
    cpu_model: str | None = None
    disk_total: int | None = None
    disk_used: int | None = None
    proxy_cert_expires_at: float | None = None


class VpnEndpoint(BaseModel):
    """One server of a VPN profile, as the profile's endpoint list keeps it.

    Attributes:
        id: Generated identifier.
        label: What users see; the server's host name unless renamed.
        host: Host name or address of the server.
        port: Its port.
        proto: `udp` or `tcp`; WireGuard is always `udp`.
        public_key: The server's WireGuard public key; empty for OpenVPN.
        allowed_ips: The WireGuard peer's allowed addresses.
    """

    id: str = Field(..., pattern=r"^[A-Za-z0-9_-]{1,64}$")
    label: str = Field(..., min_length=1, max_length=120)
    host: str = Field(..., min_length=1, max_length=253)
    port: int = Field(..., ge=1, le=65535)
    proto: str = Field(default="udp", pattern=r"^(udp|tcp)$")
    public_key: str = ""
    allowed_ips: str = "0.0.0.0/0"
    #: Whether a WireGuard preshared key is held for the peer; the key itself stays on the server.
    has_preshared_key: bool = False


class VpnEndpointChoice(BaseModel):
    """An endpoint as the launcher offers it."""

    id: str
    label: str


class VpnChoice(BaseModel):
    """A VPN profile as the launcher offers it to a user: its published endpoints, the first the default."""

    id: str
    name: str
    kind: str
    endpoints: list[VpnEndpointChoice] = []


class VpnTunnel(BaseModel):
    """A gateway up somewhere in the deployment: one connection to the provider.

    Attributes:
        endpoint: Id of the endpoint it is connected to.
        label: The endpoint's label.
        node: Name of the node running it.
        sessions: Sessions on that node that leave through it.
        state: The gateway container's state on this node, `healthy` while the tunnel carries
            traffic; `running` for another node's, which reports its sessions and no more.
    """

    endpoint: str
    label: str
    node: str = ""
    sessions: int = 0
    state: str = ""


class VpnEndpointEdit(BaseModel):
    """An endpoint as the editor sends it back: an existing one by id, a new one without.

    Attributes:
        preshared_key: A new WireGuard preshared key; `None` keeps the one held, empty drops it.
    """

    id: str | None = Field(default=None, pattern=r"^[A-Za-z0-9_-]{1,64}$")
    label: str = Field(default="", max_length=120)
    host: str = Field(..., min_length=1, max_length=253)
    port: int = Field(..., ge=1, le=65535)
    proto: str = Field(default="udp", pattern=r"^(udp|tcp)$")
    public_key: str = Field(default="", max_length=120)
    preshared_key: str | None = Field(default=None, max_length=120)
    allowed_ips: str = Field(default="0.0.0.0/0", max_length=512)


class VpnEndpointsImport(BaseModel):
    """Add the endpoints of an uploaded config file or archive to a profile."""

    filename: str = Field(..., min_length=1, max_length=255)
    upload_id: str
    total_chunks: int = Field(..., ge=1)


class VpnProfileView(BaseModel):
    """A VPN profile as the dashboard shows it; the template and the credentials stay on the server.

    Attributes:
        id: Generated identifier.
        name: Name shown to users.
        kind: `wireguard`, `openvpn`, or `tailscale`.
        endpoints: Every endpoint the import found; a mesh profile has the one its plane answers on.
        control_url: The coordination plane of a mesh profile; empty for the other kinds.
        mesh_direct: Whether a mesh profile's client may hold direct paths to its peers.
        mesh_egress: How a mesh profile's sessions leave what the mesh does not answer for:
            `direct` by the node, `mesh` not at all, or `exit` by `mesh_exit_node`.
        mesh_exit_node: The peer a mesh profile's sessions leave by where `mesh_egress` is `exit`.
        published: Ids of the endpoints users may pick, in the order offered; empty publishes the first endpoint.
        max_tunnels: Connections the deployment may have up for the profile at once; 0 for no limit.
        users: Usernames the profile is open to (`all` for everyone).
        groups: Groups the profile is open to (`all` for everyone).
        has_credentials: Whether an OpenVPN username and password are kept.
        needs_credentials: Whether the OpenVPN template asks for them.
        tunnels: The gateways of the profile up across the deployment.
        created: Unix time the profile was imported.
    """

    id: str
    name: str
    kind: str
    endpoints: list[VpnEndpoint] = []
    control_url: str = ""
    mesh_direct: bool = False
    mesh_egress: str = "direct"
    mesh_exit_node: str = ""
    published: list[str] = []
    max_tunnels: int = 0
    users: list[str] = ["all"]
    groups: list[str] = ["all"]
    has_credentials: bool = False
    needs_credentials: bool = False
    tunnels: list[VpnTunnel] = []
    created: float = 0


class VpnImportRequest(BaseModel):
    """Import VPN profiles from an uploaded config file or an archive of them.

    Attributes:
        name: Name of the profile; a bundle that holds several templates makes several profiles, named after it.
        filename: Name of the uploaded file, which tells an archive from a single config.
        upload_id: The chunked upload holding it.
        total_chunks: Chunks of that upload.
        kind: The type the administrator chose, which the config must be.
        username: OpenVPN username, for a template that asks for one.
        password: OpenVPN password.
        users: Usernames the profiles are open to.
        groups: Groups the profiles are open to.
    """

    name: str = Field(..., min_length=1, max_length=80)
    filename: str = Field(..., min_length=1, max_length=255)
    upload_id: str
    total_chunks: int = Field(..., ge=1)
    #: `wireguard` or `openvpn` when the administrator chose; a config of the other kind is refused.
    kind: str | None = Field(default=None, pattern=r"^(wireguard|openvpn)$")
    username: str = ""
    password: str = ""
    users: list[str] = ["all"]
    groups: list[str] = ["all"]


class VpnMeshImport(BaseModel):
    """Make a profile that joins a coordination plane, which is an address and a key rather than a file.

    Attributes:
        name: Name of the profile.
        kind: Which mesh; `tailscale` speaks to Tailscale and to a self-hosted Headscale alike.
        control_url: The coordination plane, as an `http` or `https` URL.
        join_key: The pre-authentication key a gateway joins with.
        hostname: What every gateway's name on the mesh starts with; each adds its node and
            itself. `sealskin` when empty.
        tags: Tags to advertise, comma separated, for a plane whose policy grants them to the key.
        direct: Whether the client may hold direct paths to peers, which widens the gateway's egress.
        egress: How the sessions leave what the mesh does not answer for: `direct` by this node,
            `mesh` not at all, or `exit` by the peer `exit_node` names.
        exit_node: The peer an `egress` of `exit` leaves by.
        users: Usernames the profile is open to.
        groups: Groups the profile is open to.
    """

    name: str = Field(..., min_length=1, max_length=80)
    kind: str = Field(default="tailscale", pattern=r"^tailscale$")
    control_url: str = Field(..., min_length=1, max_length=512)
    join_key: str = Field(..., min_length=1, max_length=2048)
    hostname: str = Field(default="", max_length=40)
    tags: str = Field(default="", max_length=256)
    direct: bool = True
    egress: Literal["direct", "mesh", "exit"] = "direct"
    exit_node: str = Field(default="", max_length=120)
    users: list[str] = ["all"]
    groups: list[str] = ["all"]


class VpnProfileUpdate(BaseModel):
    """Change a VPN profile; a field left out keeps its value, and credentials given replace the kept ones.

    Attributes:
        labels: New labels keyed by endpoint id.
        endpoints: The whole endpoint list as edited; one left out is removed, one without an
            id is new.
        join_key: A replacement key for a mesh profile, whose key the plane may expire.
        egress: How a mesh profile's sessions leave what the mesh does not answer for.
        exit_node: The peer an `egress` of `exit` leaves by.
    """

    name: str | None = Field(default=None, min_length=1, max_length=80)
    published: list[str] | None = None
    max_tunnels: int | None = Field(default=None, ge=0)
    users: list[str] | None = None
    groups: list[str] | None = None
    labels: dict[str, str] | None = None
    endpoints: list[VpnEndpointEdit] | None = None
    username: str | None = None
    password: str | None = None
    join_key: str | None = Field(default=None, min_length=1, max_length=2048)
    egress: Literal["direct", "mesh", "exit"] | None = None
    exit_node: str | None = Field(default=None, max_length=120)


class BakeFile(BaseModel):
    """A file a Bakery recipe copies into its image.

    Attributes:
        name: The name it has in the build context, under `files/`.
        hash: SHA-256 of its content, which names the shared object that holds it.
        size: Its size in bytes.
    """

    name: str
    hash: str
    size: int = 0


class BakeEnv(BaseModel):
    """One environment variable an `env` step sets in the image."""

    name: str
    value: str = ""


class BakeStep(BaseModel):
    """One step of a guided Bakery recipe; `app.bakery` renders each kind to Dockerfile lines.

    Attributes:
        id: What the editor and the rendered blocks name the step by.
        kind: `packages` installs with the distribution's package manager; `app` installs an
            application of the Bakery's catalog; `ppa` installs from a personal package archive;
            `download` fetches `url`; `desktop` writes a desktop entry; `files` copies uploaded
            files to `dest`; `fonts` installs font packs and uploaded fonts; `certificates`
            trusts uploaded certificates; `env` sets variables; `proxy` sets the proxy and
            mirror variables; `docker` installs Docker; `devkit` installs a language's
            toolchain; `launch` writes the session's start command; `startup` adds a script the container runs as it starts; `run`
            runs shell commands; `raw` is Dockerfile text as written.
        note: The step's title in the build log.
        enabled: Whether the step is rendered.
        packages: Package names of a `packages` or `ppa` step, or of a `devkit` step in its language's own form.
        files: Names of the recipe's files a `files`, `certificates`, or `fonts` step takes, or the icon of a `desktop` step.
        dest: Where a `files` step copies to, or a `download` step saves or unpacks to.
        executable: Make the copied or downloaded file executable.
        extract: Unpack the tar archives of a `files` step at `dest`.
        url: The address a `download` step fetches.
        sha256: The checksum the download must have, or empty.
        action: What a `download` step does with the file: `save` it at `dest`,
            `extract` it there, `install` it as a package, or unpack it as an `appimage` at `dest`.
        env: The variables of an `env` step.
        script: The shell commands of a `run`, `launch`, or `startup` step, one per line.
        text: The instructions of a `raw` step.
        options: What the other kinds are set by, as `app.bakery` reads them for each.
    """

    model_config = ConfigDict(extra="ignore")

    id: str = Field(default_factory=lambda: uuid.uuid4().hex[:8])
    kind: Literal[
        "packages",
        "app",
        "ppa",
        "download",
        "desktop",
        "files",
        "fonts",
        "certificates",
        "env",
        "proxy",
        "docker",
        "devkit",
        "launch",
        "startup",
        "run",
        "raw",
    ]
    note: str = Field(default="", max_length=120)
    enabled: bool = True
    packages: list[str] = []
    files: list[str] = []
    dest: str = ""
    executable: bool = False
    extract: bool = False
    url: str = ""
    sha256: str = ""
    action: Literal["save", "extract", "install", "appimage"] = "save"
    env: list[BakeEnv] = []
    script: str = ""
    text: str = ""
    options: dict[str, bool | str | list[str]] = Field(default_factory=dict, max_length=32)


class RecipeContent(BaseModel):
    """What a Bakery recipe builds: the layer an administrator puts on an application's image.

    Attributes:
        mode: `guided` renders `steps`; `dockerfile` builds `dockerfile` as written.
        family: The distribution family the steps render for, overriding the image's own
            (`alpine`, `arch`, `debian`, `fedora`), or empty.
        steps: The steps of a guided recipe, in order.
        dockerfile: The text of a `dockerfile` recipe; the application's image is its `BASE_IMAGE` build argument.
        files: The files the build context holds under `files/`.
    """

    model_config = ConfigDict(extra="ignore")

    mode: Literal["guided", "dockerfile"] = "guided"
    family: str = ""
    steps: list[BakeStep] = Field(default_factory=list, max_length=200)
    dockerfile: str = ""
    files: list[BakeFile] = []


class BakeRecipe(RecipeContent):
    """What a baked application is built from: a copy of the recipe version it was baked from.

    Attributes:
        app_id: The installed application whose image the recipe builds on, and whose sessions run the result.
        enabled: Whether sessions run the baked image; off, they run the application's own.
        recipe_id: The recipe it was baked from.
        version: The version of that recipe it was baked from.
    """

    app_id: str
    enabled: bool = True
    recipe_id: str = ""
    version: int = 0


class RecipeVersion(RecipeContent):
    """One saved version of a recipe.

    Attributes:
        version: Its number, one more than the version saved before it.
        saved_at: When it was saved, or 0 for a recipe kept before recipes had versions.
    """

    version: int
    saved_at: float = 0.0


class Recipe(BaseModel):
    """A Bakery recipe, kept apart from the applications baked from it.

    Attributes:
        id: Generated identifier.
        name: What the Bakery lists it by.
        base_app_id: The installed application whose image it builds on.
        versions: Its last saved versions, oldest first; the last is the recipe as it is now.
    """

    model_config = ConfigDict(extra="ignore")

    id: str
    name: str
    base_app_id: str
    versions: list[RecipeVersion] = Field(min_length=1)


class ProotCatalogApp(BaseModel):
    """One app of a PRoot Apps catalog: a package of a remote.

    Attributes:
        remote: The remote the app is published from, as `prootapps.Remote` reads it: a GitHub
            `owner/repo`, or a metadata base URL and a registry separated by a space.
        name: The app's name there, which is its image tag.
    """

    remote: str = Field(..., max_length=512, pattern=r"^([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+|https?://\S+\s+\S+)$")
    name: str = Field(..., pattern=r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$")


class ProotCatalog(BaseModel):
    """A PRoot Apps catalog: the apps an administrator picked for a folder sessions install from.

    Attributes:
        id: Generated identifier; the folder of the catalog on every node.
        name: Name shown in the dashboard and the user and group settings.
        apps: The apps in the catalog.
        auto_update: Fetch the apps again on the auto-update interval when their package changed.
        revision: Bumped by every change and by an update asked for by hand; a node whose copy
            is of an older revision syncs it.
    """

    id: str = Field(..., pattern=r"^[A-Za-z0-9_-]{1,64}$")
    name: str = Field(..., min_length=1, max_length=80)
    apps: list[ProotCatalogApp] = []
    auto_update: bool = True
    revision: int = 1


class BrowserPolicy(BaseModel):
    """A browser policy: the settings an application's sessions start their browsers under.

    Attributes:
        id: Generated identifier; what an installed application names the policy by.
        name: Name shown in the dashboard.
        chromium: Policies a Chromium-family browser enforces, by policy name.
        chromium_recommended: Policies a Chromium-family browser takes as defaults the user may change.
        firefox: Policies a Firefox-family browser enforces, by policy name.
    """

    id: str = Field(..., pattern=r"^[A-Za-z0-9_-]{1,64}$")
    name: str = Field(..., min_length=1, max_length=80)
    chromium: dict[str, Any] = Field(default_factory=dict)
    chromium_recommended: dict[str, Any] = Field(default_factory=dict)
    firefox: dict[str, Any] = Field(default_factory=dict)


class CollaborationProfile(BaseModel):
    """A collaboration profile: the features of the rooms its users and groups start.

    Attributes:
        id: Generated identifier; what a user or group names the profile by.
        name: Name shown in the dashboard.
        chat: The room has its chat.
        webcams: Participants may show their cameras.
        microphones: Participants may speak.
        app_switcher: The controller may start, stop, and switch the session's applications.
        gamepads: The controller may hand gamepad slots to participants.
        input_handoff: The controller may hand mouse and keyboard to a participant.
        participant_invites: The controller may invite participants, who join with camera and microphone.
        readonly_invites: Read-only viewers may be invited, who watch and listen.
        participants_share: Participants may pass the read-only invite on.
        resolution: `follow` sizes the stream to whoever holds mouse and keyboard; `controller`
            keeps it at the controller's.
        max_viewers: Most people in the room at once beside the controller; negative for no limit.
    """

    id: str = Field(..., pattern=r"^[A-Za-z0-9_-]{1,64}$")
    name: str = Field(..., min_length=1, max_length=80)
    chat: bool = True
    webcams: bool = True
    microphones: bool = True
    app_switcher: bool = True
    gamepads: bool = True
    input_handoff: bool = True
    participant_invites: bool = True
    readonly_invites: bool = True
    participants_share: bool = True
    resolution: Literal["follow", "controller"] = "follow"
    max_viewers: int = Field(default=-1, ge=-1, le=1000)

    @model_validator(mode="after")
    def _invitable(self) -> CollaborationProfile:
        if not (self.participant_invites or self.readonly_invites):
            raise ValueError("A collaboration profile keeps participant or read-only invites on.")
        return self


class CollaborationProfileName(BaseModel):
    """What a user or group setting picks a collaboration profile by."""

    id: str
    name: str


class BrowserPolicyName(BaseModel):
    """What an installed application picks a browser policy by."""

    id: str
    name: str


class ProotCatalogName(BaseModel):
    """What a user or group setting picks a catalog by."""

    id: str
    name: str


class ProotCatalogStatus(ProotCatalog):
    """A catalog with the state of this node's copy of it.

    Attributes:
        state: `pending` before the first sync, `syncing`, `ready`, or `error`.
        message: What the last sync reported, or the error that ended it.
        synced_revision: The revision this node's copy was made from.
        synced_at: Unix time the last sync finished.
        done: Apps handled so far by a running sync.
        total: Apps a running sync handles.
        current: The app a running sync is on.
        size: Bytes the copy takes on this node.
        present: Apps whose package is in the copy, keyed by image folder.
    """

    state: str = "pending"
    message: str = ""
    synced_revision: int = 0
    synced_at: float | None = None
    done: int = 0
    total: int = 0
    current: str = ""
    size: int = 0
    present: dict[str, dict[str, Any]] = {}


class ProotRemoteApp(BaseModel):
    """An app a PRoot Apps remote publishes, as its metadata lists it.

    Attributes:
        remote: The remote.
        name: The app's name, its image tag.
        full_name: Display name.
        description: What the app is.
        arch: Comma-separated platforms the package is built for.
        icon: URL of the app's icon.
        disabled: The remote marks the app as not offered.
    """

    remote: str
    name: str
    full_name: str = ""
    description: str = ""
    arch: str = ""
    icon: str = ""
    disabled: bool = False


class User(BaseModel):
    """A user or administrator."""

    username: str
    public_key: str
    is_admin: bool
    settings: UserSettings | None = None
    #: Waiting for an administrator (see `user_manager.held`); set in the dashboard's listing.
    held: bool = False
    #: Signs in as an administrator (see `user_manager.administers`); set in the dashboard's listing.
    admin: bool = False


class Group(BaseModel):
    """A group of users sharing settings.

    Attributes:
        builtin: The group has no file and cannot be changed: `default`, the
            settings of a user in no other group.
    """

    name: str
    settings: GroupSettings
    builtin: bool = False


class ManagementDataResponse(BaseModel):
    """Everything the admin dashboard needs in one call."""

    admins: list[User]
    users: list[User]
    groups: list[Group]
    server_public_key: str
    api_port: int
    session_port: int
    gpus: list[GPUInfo] = []
    proot_catalogs: list[ProotCatalogName] = []
    proot_remote: str = ""
    browser_policies: list[BrowserPolicyName] = []
    collaboration_profiles: list[CollaborationProfileName] = []


class CreateUserRequest(BaseModel):
    """Create a user, optionally with a supplied public key."""

    username: str
    public_key: str | None = None
    settings: UserSettings


class CreateUserResponse(BaseModel):
    """Created user plus the generated private key, if any."""

    user: User
    private_key: str | None


class UpdateUserRequest(BaseModel):
    """Replace a user's settings."""

    settings: UserSettings


class CreateGroupRequest(BaseModel):
    """Create a group."""

    name: str = Field(..., pattern=r"^[a-zA-Z0-9_-]+$")
    settings: GroupSettings


class UpdateGroupRequest(BaseModel):
    """Replace a group's settings."""

    settings: GroupSettings


class ApproveUserRequest(BaseModel):
    """Let a held user in, placed in `groups`; none leaves the user in `default`."""

    groups: list[str] = []


class CreateMetaAppRequest(BaseModel):
    """Create a meta-app derived from an installed app."""

    name: str
    base_app_id: str
    logo: str
    custom_autostart_script_b64: str | None = None
    custom_autostart_wayland_script_b64: str | None = None
    users: list[str]
    groups: list[str]


class LaunchMetaCustomizeRequest(BaseModel):
    """Launch a meta-app with its template mounted read-write."""

    application_id: str
    language: str | None = None
    timezone: str | None = None
    selected_gpu: str | None = None
    wayland_mode: bool = True


class CreateAdminRequest(BaseModel):
    """Create an administrator."""

    username: str
    public_key: str | None = None


class HomeDirectoryList(BaseModel):
    """Home directories of a user."""

    home_dirs: list[str]


class HomeDirectoryCreate(BaseModel):
    """Create a home directory."""

    home_name: str = Field(..., pattern=r"^[a-zA-Z0-9_-]+$")


class ActiveSessionInfo(BaseModel):
    """A running session as seen by its owner."""

    session_id: str
    app_id: str
    app_name: str
    app_logo: str
    created_at: float
    session_url: str
    launch_context: dict[str, Any] | None = None
    is_collaboration: bool = False
    own_origin: bool = False
    node: str = ""
    home: str = ""
    gpu: bool = False
    gpu_device: str = ""
    #: Name of the VPN profile the session leaves through, when it does.
    vpn: str = ""
    language: str = ""
    wayland_mode: bool = True


class OpenUrlRequest(BaseModel):
    """An address for a running session to open, held to what a launch takes (see `LaunchRequestURL`)."""

    url: str = Field(max_length=8192, pattern=r"^(?:(?:https?|ftp)://|magnet:\?)[^\s\x00-\x1f\x7f]+$")


class SendFileToSessionRequest(BaseModel):
    """Deliver an uploaded file into a running session."""

    filename: str
    upload_id: str
    total_chunks: int


class UserSessionList(BaseModel):
    """Sessions grouped by user for the admin view."""

    username: str
    sessions: list[ActiveSessionInfo]


class UploadInitiateRequest(BaseModel):
    """Start a chunked upload."""

    filename: str
    total_size: int


class UploadInitiateResponse(BaseModel):
    """Identifier of a chunked upload."""

    upload_id: str


class UploadChunkRequest(BaseModel):
    """One chunk of a chunked upload."""

    upload_id: str
    chunk_index: int
    chunk_data_b64: str


class UploadToStorageRequest(BaseModel):
    """Finalise an upload into the user's shared files."""

    filename: str
    upload_id: str
    total_chunks: int
    home_name: str


class FileListItem(BaseModel):
    """A directory entry."""

    name: str
    path: str
    is_dir: bool
    size: int
    mtime: float


class FileListResponse(BaseModel):
    """A page of directory entries."""

    items: list[FileListItem]
    path: str
    page: int
    per_page: int
    total: int


class CreateFolderRequest(BaseModel):
    """Create a folder inside a home directory."""

    path: str
    folder_name: str = Field(..., pattern=r"^[^/\\]+$")


class DeleteItemsRequest(BaseModel):
    """Delete files or folders inside a home directory."""

    paths: list[str]


class DeleteTaskResponse(BaseModel):
    """Handle of a background deletion."""

    message: str
    task_id: str


class DeleteStatusResponse(BaseModel):
    """Progress of a background deletion."""

    status: str
    message: str | None = None


class FinalizeUploadToDirRequest(BaseModel):
    """Finalise an upload into a directory of a home directory."""

    path: str
    filename: str
    upload_id: str
    total_chunks: int


class FileChunkResponse(BaseModel):
    """A chunk of a downloaded file."""

    chunk_data_b64: str
    is_last_chunk: bool


class GenericSuccessMessage(BaseModel):
    """A simple success message."""

    message: str


class ShareFileRequest(BaseModel):
    """Create a public share of a file."""

    home_dir: str
    path: str
    password: str | None = None
    expiry_hours: int | None = None


class PublicShareInfo(BaseModel):
    """A public share as shown to its owner."""

    share_id: str
    original_filename: str
    size_bytes: int
    created_at: float
    expiry_timestamp: float | None = None
    has_password: bool
    url: str


class PublicShareMetadata(BaseModel):
    """On-disk metadata of a public share."""

    owner_username: str
    original_filename: str
    created_at: float
    size_bytes: int
    password_hash: str | None = None
    expiry_timestamp: float | None = None


class LaunchRequestFilePath(BaseModel):
    """Launch an application with a file already on the server."""

    application_id: str
    home_name: str | None = None
    filename: str
    language: str | None = None
    timezone: str | None = None
    selected_gpu: str | None = None
    wayland_mode: bool = True
    #: Id of the VPN profile the session's traffic leaves through, and of its endpoint (see `app.vpn`).
    vpn: str | None = None
    vpn_endpoint: str | None = None


class LaunchFromStorageRequest(BaseModel):
    """Ask the client to open the launcher for a server-side file."""

    filename: str
