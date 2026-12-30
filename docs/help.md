# Help

## On a Windows PC

| What you see | What to do |
| --- | --- |
| "Windows protected your PC" | Click **More info**, then **Run anyway**. |
| "The app files are missing" | The zip wasn't unzipped. Right-click it, choose **Extract All…**, and run the installer from the new folder. |
| "Looney TV is open" | Close Looney TV and run the installer again. |
| Nothing happens when you open it | Restart the PC and try again. Still nothing? Run the installer again. |
| My List or Continue Watching is empty | Normal on a new install. They fill up as you watch and add things. |
| A paid service asks you to sign in | Open that service in Microsoft Edge, sign in once, and let Edge save the password. |
| It stops at "Who's watching?" | Your profile name doesn't match. See below. |
| Voice search doesn't hear you | In Windows, open **Settings → Privacy & security → Microphone** and allow desktop apps. |

### Change your profile name

1. Close Looney TV.
2. Press **Windows + R**, paste `%LOCALAPPDATA%\LooneyTV`, and press **Enter**.
3. Delete **profiles.json**, then run the installer again. It will ask for your name.

### Undo an update

In `C:\LooneyTV`, delete **LooneyTV.exe** and rename **LooneyTV.previous.exe** to **LooneyTV.exe**.

## On a Fire Stick or X96

| What you see | What to do |
| --- | --- |
| "Could not reach the…" | Check that the TV device is on, on the same network as the PC, and that debugging is on. Its address can change, so look it up again. |
| No question appears on the TV | Unplug the device for 10 seconds, plug it back in, and run the installer again. |
| "Did not install" | It may be full. Remove an app you don't use and try again. |
