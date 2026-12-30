<p align="center"><img src="docs/images/hero.png" alt="Looney TV: movies, shows, anime, YouTube, live TV and sports on one screen" width="100%"></p>

<p align="center">
  <a href="docs/install-windows.md"><b>Install on Windows</b></a> &nbsp;·&nbsp;
  <a href="docs/install-fire-stick.md"><b>Fire Stick</b></a> &nbsp;·&nbsp;
  <a href="docs/install-x96.md"><b>X96 box</b></a> &nbsp;·&nbsp;
  <a href="docs/how-it-works.md"><b>How it works</b></a> &nbsp;·&nbsp;
  <a href="docs/help.md"><b>Help</b></a>
</p>

Looney TV puts everything you watch behind one remote. It finds free media, opens the services you already pay for, blocks
ads on the web pages it opens, and keeps your watch history on your own device.

## Get it

| Device | Guide | Status |
| --- | --- | --- |
| **Windows PC** | [Install on Windows](docs/install-windows.md) | **Ready.** [Download the latest version](../../releases/latest) |
| **Fire Stick 4K** | [Install on a Fire Stick](docs/install-fire-stick.md) | App files not added yet |
| **X96 box** | [Install on an X96](docs/install-x96.md) | App files not added yet |

On a PC: download **Looney-TV-Windows.zip**, extract it, and double-click **Install Looney TV**. That's the whole install.

## Take a look

<img src="docs/images/home.jpg" alt="The home screen: one large title in a frame of light, with a row of posters beside it" width="100%">

**Home.** One title in focus, everything else a press away. Rows cover your services, genres and what you left unfinished.

<img src="docs/images/title.jpg" alt="The page for a movie, with Play, My List, Trailer, Like and recommendations" width="100%">

**Every title says where it plays.** Pick a place, save it, like it, watch the trailer, or see more like it.

<table>
  <tr>
    <td width="50%"><img src="docs/images/live-tv.jpg" alt="Live TV with a channel list and what is on now and next"></td>
    <td width="50%"><img src="docs/images/sports.jpg" alt="Sports, with live channels and league filters"></td>
  </tr>
  <tr>
    <td><b>Live TV.</b> 287 free channels with a real guide. Type a number to jump.</td>
    <td><b>Sports.</b> Scores, live channels and the teams you follow.</td>
  </tr>
  <tr>
    <td><img src="docs/images/anime.jpg" alt="The anime section"></td>
    <td><img src="docs/images/quick-menu.jpg" alt="The quick menu over a title"></td>
  </tr>
  <tr>
    <td><b>Anime.</b> Its own section, English dubs first.</td>
    <td><b>Quick menu.</b> Hold OK on anything to play, save or rate it.</td>
  </tr>
</table>

## What happens when you press Play

<img src="docs/images/how-it-works.png" alt="You press Play. Looney TV opens your paid service, a free source or YouTube, then saves your place on your own device." width="100%">

## What makes it different

### It finds free media
Free channels and libraries such as **Pluto TV, Tubi, The Roku Channel, Plex, PBS, Kanopy** and **Twitch** sit next to your
paid services. Looney TV can also look through web sources and sites you add yourself. It checks that a stream is the right
title and episode, skips camera recordings, and starts with the best picture.

### It removes ads where it can
| Where | Ads |
| --- | --- |
| Web pages it opens | Blocked by **uBlock Origin Lite** and a built-in block list. Pop-ups and forced redirects are stopped too. |
| YouTube | Plays in the built-in player, without YouTube's ad breaks. |
| Netflix, Hulu and other paid services | Unchanged. If your plan has ads, you still see them. |
| Live channels | Unchanged. Broadcast ad breaks are part of the channel. |

### It keeps your history at home
- **Its own progress tracker.** Where you stopped, what you finished, My List and your ratings live in one file on your device.
- **No Looney TV account, no analytics.** There is no Looney TV server.
- **Voice search runs on your PC.** Your voice isn't sent anywhere.
- **Your devices can sync directly** over your home network.

The services and sites you open can still see what you do there, the same as in any browser.

### It drives your paid services for you
**Netflix, Hulu, Max, Disney+, Prime Video, Paramount+, Peacock** and **Apple TV** open full screen on the right title. Looney
TV picks your profile and presses Play. It uses the sign-ins saved in Microsoft Edge, never reads your password, and never
buys anything.

## What it's made of

| Part | What it does |
| --- | --- |
| [Rust](https://www.rust-lang.org) | The whole app |
| [Slint](https://slint.dev) | Every screen you see |
| [mpv](https://mpv.io) | Plays video |
| [yt-dlp](https://github.com/yt-dlp/yt-dlp) | Gets YouTube videos to the player |
| [uBlock Origin Lite](https://github.com/uBlockOrigin/uBOL-home) | Blocks ads and trackers on web pages |
| [whisper.cpp](https://github.com/ggml-org/whisper.cpp) | Turns speech into text on your PC |
| [SQLite](https://sqlite.org) | Stores your progress, lists and ratings |
| WebView2 and Microsoft Edge | Show web pages and paid services |
| JustWatch, TMDB, AniList, TVmaze, ESPN | Posters, details, where things stream, and scores |

[**How it works, step by step**](docs/how-it-works.md) &nbsp;·&nbsp; [**Build it yourself**](docs/for-developers.md)

---

<sub>Posters, logos and names belong to their owners. Looney TV isn't connected to any of the services it opens. Only watch
what you have the right to watch where you live.</sub>
