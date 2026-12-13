"""Uploads CodeBapu's videos to YouTube through the YouTube Data API.

Your Google credentials never live in the repository:
    %APPDATA%\\codebapu-youtube\\client_secret.json   the OAuth client you download from Google Cloud
    %APPDATA%\\codebapu-youtube\\token.json           written after you sign in (delete it to sign out)

    python yt.py whoami                  sign in (opens a browser) and show the channel
    python yt.py upload youtube          upload one entry from videos.json (also: short)
    python yt.py status VIDEO_ID         processing state and privacy of an uploaded video
    python yt.py publish VIDEO_ID        make an uploaded video public
    python yt.py channel                 set the channel banner, description and keywords from videos.json
    python yt.py signout                 forget the saved sign-in

Uploads from a Google Cloud project that YouTube has not audited stay
private (YouTube locks them); `publish` works once the project is approved.
"""

import json
import os
import sys
from pathlib import Path

from google.auth.transport.requests import Request
from google.oauth2.credentials import Credentials
from google_auth_oauthlib.flow import InstalledAppFlow
from googleapiclient.discovery import build
from googleapiclient.errors import HttpError
from googleapiclient.http import MediaFileUpload

HERE = Path(__file__).parent
SECRETS = Path(os.environ.get("APPDATA", Path.home())) / "codebapu-youtube"
CLIENT = SECRETS / "client_secret.json"
TOKEN = SECRETS / "token.json"
# Upload, set thumbnails and captions, manage playlists. Not delete-account or anything broader.
SCOPES = ["https://www.googleapis.com/auth/youtube.force-ssl"]


def service():
    if not CLIENT.exists():
        sys.exit(
            f"Missing {CLIENT}\n"
            "Create an OAuth client (type: Desktop app) in Google Cloud and save its JSON there."
        )
    creds = Credentials.from_authorized_user_file(str(TOKEN), SCOPES) if TOKEN.exists() else None
    if creds and creds.expired and creds.refresh_token:
        try:
            creds.refresh(Request())
        except Exception:
            creds = None  # e.g. testing-mode tokens expire after 7 days: sign in again
    if not creds or not creds.valid:
        flow = InstalledAppFlow.from_client_secrets_file(str(CLIENT), SCOPES)
        print("A browser window will open: sign in with the YouTube account and click Allow.")
        # select_account: always show the account chooser, so the right account (and channel) is picked.
        creds = flow.run_local_server(port=0, prompt="consent select_account")
        SECRETS.mkdir(parents=True, exist_ok=True)
        TOKEN.write_text(creds.to_json(), encoding="utf-8")
    return build("youtube", "v3", credentials=creds)


def whoami():
    yt = service()
    r = yt.channels().list(part="snippet,statistics,status", mine=True).execute()
    if not r.get("items"):
        print("Signed in, but this account has no YouTube channel yet: create one at youtube.com first.")
        return
    ch = r["items"][0]
    print(f"Channel: {ch['snippet']['title']}  (id {ch['id']})")
    print(f"URL:     https://www.youtube.com/channel/{ch['id']}")
    print(f"Videos:  {ch['statistics'].get('videoCount', '0')}, subscribers: {ch['statistics'].get('subscriberCount', '0')}")
    print(f"Long uploads allowed: {ch['status'].get('longUploadsStatus', 'unknown')}")


def upload(name: str):
    meta = json.loads((HERE / "videos.json").read_text(encoding="utf-8"))
    v = meta["videos"][name]
    path = (HERE / v["file"]).resolve()
    if not path.exists():
        sys.exit(f"Missing {path}: render it first (marketing/video/render.js).")
    yt = service()
    body = {
        "snippet": {
            "title": v["title"],
            "description": v["description"],
            "tags": v.get("tags", []),
            "categoryId": v.get("category", "28"),
            "defaultLanguage": "en",
            "defaultAudioLanguage": "en",
        },
        "status": {
            "privacyStatus": v.get("privacy", "private"),
            "selfDeclaredMadeForKids": False,
            # The narration is an AI voice: disclose it.
            "containsSyntheticMedia": True,
        },
    }
    req = yt.videos().insert(
        part="snippet,status",
        body=body,
        media_body=MediaFileUpload(str(path), chunksize=8 * 1024 * 1024, resumable=True, mimetype="video/mp4"),
    )
    print(f"Uploading {path.name}…")
    resp = None
    while resp is None:
        status, resp = req.next_chunk()
        if status:
            print(f"  {int(status.progress() * 100)}%")
    vid = resp["id"]
    print(f"Uploaded: https://youtu.be/{vid}  (privacy: {resp['status']['privacyStatus']})")

    if v.get("thumbnail"):
        try:
            yt.thumbnails().set(videoId=vid, media_body=MediaFileUpload(str((HERE / v["thumbnail"]).resolve()))).execute()
            print("  thumbnail set")
        except HttpError as e:
            print(f"  thumbnail not set ({reason(e)}); custom thumbnails need a phone-verified channel")
    if v.get("captions"):
        try:
            yt.captions().insert(
                part="snippet",
                body={"snippet": {"videoId": vid, "language": "en", "name": "English", "isDraft": False}},
                media_body=MediaFileUpload(str((HERE / v["captions"]).resolve()), mimetype="application/octet-stream"),
            ).execute()
            print("  captions added")
        except HttpError as e:
            print(f"  captions not added ({reason(e)})")
    try:
        add_to_playlist(yt, vid, meta["playlist"])
    except HttpError as e:
        print(f"  not added to the playlist ({reason(e)})")


def add_to_playlist(yt, vid: str, pl: dict):
    found = yt.playlists().list(part="snippet", mine=True, maxResults=50).execute().get("items", [])
    match = next((p for p in found if p["snippet"]["title"] == pl["title"]), None)
    if match:
        pid = match["id"]
    else:
        pid = yt.playlists().insert(
            part="snippet,status",
            body={"snippet": {"title": pl["title"], "description": pl["description"]}, "status": {"privacyStatus": "public"}},
        ).execute()["id"]
    yt.playlistItems().insert(
        part="snippet", body={"snippet": {"playlistId": pid, "resourceId": {"kind": "youtube#video", "videoId": vid}}}
    ).execute()
    print(f"  added to playlist “{pl['title']}”")


def status(vid: str):
    r = service().videos().list(part="status,processingDetails,snippet", id=vid).execute()
    if not r.get("items"):
        sys.exit("No such video on this channel.")
    it = r["items"][0]
    print(f"{it['snippet']['title']}")
    print(f"  privacy: {it['status']['privacyStatus']}, upload: {it['status']['uploadStatus']}")
    if it["status"].get("rejectionReason") or it["status"].get("failureReason"):
        print(f"  problem: {it['status'].get('rejectionReason') or it['status'].get('failureReason')}")
    pd = it.get("processingDetails") or {}
    if pd:
        print(f"  processing: {pd.get('processingStatus')}")


def publish(vid: str):
    yt = service()
    it = yt.videos().list(part="status", id=vid).execute()["items"][0]
    it["status"]["privacyStatus"] = "public"
    try:
        yt.videos().update(part="status", body={"id": vid, "status": it["status"]}).execute()
        print(f"Public: https://youtu.be/{vid}")
    except HttpError as e:
        print(f"Could not make it public ({reason(e)}).")
        print("Uploads from an unaudited API project stay locked private; see marketing/youtube/README.md.")


def channel():
    meta = json.loads((HERE / "videos.json").read_text(encoding="utf-8"))["channel"]
    yt = service()
    ch = yt.channels().list(part="brandingSettings,snippet", mine=True).execute()["items"][0]
    print(f"Channel: {ch['snippet']['title']}")
    branding = ch.get("brandingSettings", {})
    branding.setdefault("channel", {})
    branding["channel"]["description"] = meta["description"]
    branding["channel"]["keywords"] = meta["keywords"]
    if meta.get("country"):
        branding["channel"]["country"] = meta["country"]
    if meta.get("banner"):
        up = yt.channelBanners().insert(media_body=MediaFileUpload(str((HERE / meta["banner"]).resolve()), mimetype="image/png")).execute()
        branding.setdefault("image", {})["bannerExternalUrl"] = up["url"]
        print("  banner uploaded")
    yt.channels().update(part="brandingSettings", body={"id": ch["id"], "brandingSettings": branding}).execute()
    print("  description and keywords set")
    print("  (the profile picture can only be changed in YouTube Studio → Customization → Branding)")


def reason(e: HttpError) -> str:
    try:
        return json.loads(e.content)["error"]["errors"][0]["reason"]
    except Exception:
        return str(e.resp.status)


def main():
    # The Windows console defaults to cp1252, which can't print arrows or emoji in titles.
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    args = sys.argv[1:]
    if not args:
        sys.exit(__doc__)
    cmd = args[0]
    if cmd == "whoami":
        whoami()
    elif cmd == "upload" and len(args) == 2:
        upload(args[1])
    elif cmd == "status" and len(args) == 2:
        status(args[1])
    elif cmd == "publish" and len(args) == 2:
        publish(args[1])
    elif cmd == "channel":
        channel()
    elif cmd == "signout":
        TOKEN.unlink(missing_ok=True)
        print("Signed out (token deleted). To also revoke access: myaccount.google.com/permissions")
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
