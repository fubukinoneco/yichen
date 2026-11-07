"""Reference channel profiles; only exact scoped account IDs identify people."""

from hashlib import sha256

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator


# Reference labels do not determine provenance; only machine identity fields are reserved.
MACHINE_IDENTITY_ATTRIBUTE_KEYS = frozenset({
    "person_id", "account_ids", "account_id", "account_key", "ingress_domain",
    "stable_endpoint", "qq_id", "channel_account_id", "yichen_native_principal_id",
})


def validate_objective_attributes(value: dict[str, str]) -> dict[str, str]:
    if MACHINE_IDENTITY_ATTRIBUTE_KEYS.intersection(value):
        raise ValueError("machine person and channel identifiers are not objective identity")
    return value


def channel_identity_group_key(domain: str, endpoint: str) -> str:
    if domain == "yichen_native" or endpoint.startswith("yichen_framework:"):
        return "yichen"
    if endpoint == "qq" or endpoint.startswith(("qq:", "onebot:")):
        return "qq"
    if endpoint.startswith(("wechat:", "weixin:")):
        return "wechat"
    return f"{domain}:{endpoint}"


class ChannelAccountIdentity(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    account_id: str = Field(min_length=1, max_length=2048)
    account_key: str = Field(min_length=1, max_length=160)
    ingress_domain: str | None = Field(default=None, min_length=1, max_length=128)
    stable_endpoint: str | None = Field(default=None, min_length=1, max_length=2048)

    @model_validator(mode="after")
    def validate_scope(self) -> "ChannelAccountIdentity":
        if (self.ingress_domain is None) != (self.stable_endpoint is None):
            raise ValueError("channel scope must have both domain and endpoint")
        for value in (self.account_id, self.account_key, self.ingress_domain, self.stable_endpoint):
            if value is not None and (not value.strip() or "\0" in value):
                raise ValueError("channel identity contains an invalid component")
        if self.ingress_domain is not None:
            digest = sha256(f"{self.ingress_domain}\0{self.stable_endpoint}\0{self.account_id}".encode()).hexdigest()
            if self.account_key != f"account_{digest[:32]}":
                raise ValueError("channel identity key does not match its exact scope")
        return self


class ChannelIdentityDetails(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    account_ids: list[ChannelAccountIdentity] = Field(min_length=1, max_length=256)
    nicknames: list[str] = Field(default_factory=list, max_length=128)
    attributes: dict[str, list[str]] = Field(default_factory=dict, max_length=64)

    @field_validator("nicknames")
    @classmethod
    def validate_nicknames(cls, values: list[str]) -> list[str]:
        if any(not value.strip() or "\0" in value or len(value.encode()) > 2048 for value in values):
            raise ValueError("invalid channel nickname")
        return values

    @field_validator("attributes")
    @classmethod
    def validate_attributes(cls, values: dict[str, list[str]]) -> dict[str, list[str]]:
        for key, entries in values.items():
            if (not key.strip() or "\0" in key or len(key.encode()) > 160
                or key in {"account_ids", "account_id", "account_key"}
                or not entries or len(entries) > 128
                or any(not item.strip() or "\0" in item or len(item.encode()) > 8192 for item in entries)):
                raise ValueError("invalid channel reference attribute")
        return values


def validate_channel_identity_groups(
    groups: dict[str, ChannelIdentityDetails], index: dict[str, str],
) -> None:
    if len(groups) > 128:
        raise ValueError("too many channel groups")
    projected: dict[str, str] = {}
    for key, group in groups.items():
        if not key.strip() or "\0" in key or len(key.encode()) > 1024:
            raise ValueError("invalid channel group")
        for account in group.account_ids:
            expected = (channel_identity_group_key(account.ingress_domain, account.stable_endpoint)
                if account.ingress_domain is not None else "unclassified")
            legacy_static_qq_group = (key == "external_channel:qq"
                and account.ingress_domain == "external_channel" and account.stable_endpoint == "qq")
            if (key != expected and not legacy_static_qq_group) or account.account_key in projected:
                raise ValueError("channel account is duplicated or assigned to the wrong group")
            projected[account.account_key] = account.account_id
    if projected != index:
        raise ValueError("channel reference profile does not match exact account index")
