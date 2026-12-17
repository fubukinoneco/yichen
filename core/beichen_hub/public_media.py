"""Private Beichen public media tool and approval markers."""

from core.web_search.public_media import PublicMediaError, canonical_media_url

from .public_web import canonical_public_web_url


PUBLIC_MEDIA_DISCOVER = "beichen.web_media.discover"
PUBLIC_MEDIA_DOWNLOAD = "beichen.web_media.download"
PUBLIC_MEDIA_DISCOVER_TOOL = "beichen_discover_public_media"
PUBLIC_MEDIA_DOWNLOAD_TOOL = "beichen_download_public_media"
PUBLIC_MEDIA_POLICY_OPERATION = "beichen.browser.public_media_policy"
PUBLIC_MEDIA_DOWNLOAD_CONFIRMATION = "beichen.public_media_download_confirmation"
PUBLIC_MEDIA_DOWNLOAD_SUBJECT = "单独批准公开素材取件"
PUBLIC_MEDIA_ATTACHMENT = "_beichen_public_media_v1"
PUBLIC_MEDIA_FORMATS = {"image/png": ("image", ".png", 8 * 2**20), "video/mp4": ("video", ".mp4", 16 * 2**20)}


def public_media_target(value: object) -> str | None:
    try:
        url = canonical_media_url(value)
    except PublicMediaError:
        return None
    # This lane uses the same exact-target rules as the native site guard.
    return url if canonical_public_web_url(url) == url else None


def public_media_download_prompt(url: str) -> str:
    return (
        "匿名获取下列准确地址的公开图片或 MP4，作为当前对话的临时受管附件。"
        "只批准这一个地址、这一次取件；不使用登录态，不转发到其他会话。"
        "这和普通搜索、读取公开网页的批准分开。\n"
        f"本次地址：{url}"
    )
