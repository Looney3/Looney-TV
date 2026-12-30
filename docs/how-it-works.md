# How it works

<img src="images/how-it-works.png" alt="From pressing Play to saving your place" width="100%">

## 1. It builds your home screen

Looney TV starts from a public list of titles. It adds posters, summaries, ratings and "where to watch" from **JustWatch**,
**TMDB**, **AniList** and **TVmaze**. What you finish, like and save moves better suggestions to the top. That scoring runs
on your device.

## 2. You pick something

Use a remote, keyboard, gamepad or your voice. When you speak, **whisper.cpp** turns it into text on your PC, and Looney TV
matches it to a title even if it misheard the name.

## 3. It finds the best place to play it

| Place | What happens |
| --- | --- |
| **A paid service you're signed in to** | It opens in Microsoft Edge behind a loading screen. Looney TV picks your profile, finds the title and presses Play. If the window ever drops out of full screen, it is put back. |
| **Free media** | Looney TV checks each source for the right title, year and episode, measures the real picture quality, drops camera recordings, and plays the best one in **mpv**. |
| **YouTube** | **yt-dlp** gets the video and **mpv** plays it. |
| **Live TV and sports** | Free public channels play in **mpv**, with guide data from public listings and scores from ESPN. |
| **Any other website** | It opens full screen with **uBlock Origin Lite** on. Pop-ups and forced redirects are blocked. |

If one place doesn't work, it tries the next one.

## 4. It remembers where you were

Your place is saved in a **SQLite** file called `looney.db`. On Windows it is in `%LOCALAPPDATA%\LooneyTV`.

| Saved there | Never saved there |
| --- | --- |
| Your place in each title | Passwords |
| What you finished | Payment details |
| My List, likes and ratings | Recordings of your voice |
| Searches and YouTube history from the app | |

A backup is made every day. If the file is ever damaged, Looney TV restores the backup by itself.

## 5. Your devices stay in step

A PC, a Fire Stick and an X96 can swap progress and lists straight over your home network, with a shared key so nobody else
can join in. Nothing goes through a server.

## What leaves your device

Looney TV has no server and sends no analytics. It does contact other companies to work: poster and title sites get the names
it looks up, and each service or website sees what you play there, as it would in a browser.
