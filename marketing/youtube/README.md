# Uploading to YouTube from the command line

`yt.py` uploads the videos in `videos.json` (title, description, tags, AI disclosure, thumbnail,
captions, playlist) through the YouTube Data API. Credentials stay outside the repository in
`%APPDATA%\codebapu-youtube\`.

## One-time setup

**1. Create the YouTube channel.** Sign in to youtube.com with the account you will publish from,
then click your picture → *Create a channel*. Add the picture and banner from `../channel/`.
To allow custom thumbnails, verify the channel's phone number at youtube.com/verify.

**2. Create a Google Cloud project** (same account) at console.cloud.google.com:
- Project picker → *New project* → name it `codebapu-youtube` → *Create*.

**3. Turn on the API:** *APIs & Services → Library* → search **YouTube Data API v3** → *Enable*.

**4. Set up sign-in** (*Google Auth Platform*, or *APIs & Services → OAuth consent screen*):
- *Branding*: app name `CodeBapu uploader`, your support email.
- *Audience*: user type **External**; under *Test users* add the account you publish from.
- *Data access*: add the scope `https://www.googleapis.com/auth/youtube.force-ssl`.

**5. Create the client:** *Clients* (or *Credentials → Create credentials → OAuth client ID*) →
application type **Desktop app** → name `yt.py` → *Create* → **Download JSON**.
Save it as `%APPDATA%\codebapu-youtube\client_secret.json`.

**6. Sign in:** `python yt.py whoami` opens a browser: choose the account and click *Allow*
(Google warns that the app is unverified: *Continue* is fine, it is your own app).

## Uploading

```
python yt.py upload youtube     # the 1:38 video, with thumbnail, captions and playlist
python yt.py upload short       # the vertical reel, as a Short
python yt.py status VIDEO_ID
python yt.py publish VIDEO_ID   # make it public, once the project is audited
```

## Why uploads stay private at first

YouTube locks videos uploaded through an unaudited API project as private. To publish through
the API, request an audit: *YouTube API Services – Audit and Quota Extension Form*
(support.google.com/youtube/contact/yt_api_form). It takes days to weeks. Until then, upload
the first videos in YouTube Studio by hand, or use the API uploads as private drafts.

While the project is in *Testing*, sign-ins expire after 7 days; `yt.py` asks you to sign in
again. Publishing the app (*Audience → Publish app*) removes that limit.

`python yt.py signout` deletes the saved sign-in; revoke access at myaccount.google.com/permissions.
