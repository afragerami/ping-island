# Changelog

Versions are numbered MAJOR.MINOR.PATCH: PATCH for fixes and small features, MINOR for big features, MAJOR for a new generation of the app.

## 1.0.17 (2026-12-31)

- Fixed: "Today" missed the data used while the app was closed, when the PC had been on since before midnight.
- Fixed: data noted on a later date, because the PC's clock was wrong once, no longer counts in this month.
- Fixed: cancelling a sign-out or shutdown during an outage no longer ends that outage in the history.
- Fixed: a settings file saved in an older encoding was ignored. A damaged one is now copied to pingisland-damaged.ini, and a card tells you the settings were reset.
- Settings and history are written so that a power cut can't leave them half empty.
- Fixed: a ping of 1000 ms or more ran into the shield icon in the bar.
- Fixed: app names and paths on App access, long city names and big data limits were cut off too early.
- Fixed: "Find problems" called the VPN server slow when it only skips some pings.

## 1.0.16 (2026-12-31)

- Fixed: after typing a monthly limit, the text box stayed behind and covered the wrong card.
- Fixed: cards wait for each other now, so on Mondays the daily summary isn't replaced by the weekly one.
- Fixed: cards that come while a full-screen app is running wait until it closes. Only short-lived news like "Internet is back" is dropped after a minute.
- Fixed: when the ping hovers around "Slow above", the outage history filled up with slow spells. Those less than 5 minutes apart now count as one.
- Fixed: one very slow ping no longer counts as a slow connection. Most pings have to be above the limit, and at least three are looked at.
- Fixed: a server typed or pasted as a link, like https://google.com/, showed "Internet is down". The name is now taken out of the link.

## 1.0.15 (2026-12-30)

- Hotspot data: a card when more than 100 MB goes by within 5 minutes on a phone hotspot, or on a network Windows treats as metered. It names the app when exact app usage is on. You can turn it off under Alerts.
- Fixed: after switching to another Wi-Fi, the old name could stay for up to a minute.

## 1.0.14 (2026-12-30)

- Data per app for today: with exact app usage on, the Data page lists the five apps that used the most today. The totals now survive a restart of the app or the PC, and start again at midnight.

## 1.0.13 (2026-12-30)

- Data per network: the Data page shows how much of this month's data went over each Wi-Fi or Ethernet network. It counts from this version on.

## 1.0.12 (2026-12-30)

- Monthly data limit, on the Data page: set how many GB your plan has and the day it starts again. A card tells you at 80% and at 100%.
- Fixed: data could be counted twice when Wi-Fi or Ethernet disconnected and came back.

## 1.0.11 (2026-12-30)

- Uses much less CPU in the background, about a sixth of before in our test. It looks up the network adapters once for all its checks, and again when Windows reports a change, instead of each check asking every second or two.

## 1.0.10 (2026-12-30)

- "New app online": a card the first time an app uses the internet, with a Block button. It learns your usual apps for 3 days first, without cards. You can turn it off under Alerts.

## 1.0.9 (2026-12-30)

- A hint when another VPN location is usually clearly faster than the one you're using, judged by the pings you had there on the same network. At most once a day. You can turn it off under Alerts.

## 1.0.8 (2026-12-30)

- DNS and IPv6 leak check, on the VPN page: says whether website lookups or IPv6 can go around your VPN, with a card when they do. It sends nothing to the internet. At most it knocks on your own router's DNS port, without asking it anything.

## 1.0.7 (2026-12-29)

- "Who is using my internet?": when your ping jumps because this PC is downloading or uploading a lot, a card names the app. With exact app usage on it knows for sure; without it, it says "Probably", or that it can't tell. The outage history notes it too. You can turn the card off under Alerts.

## 1.0.6 (2026-12-29)

- Welcome cards on the first start: how the bar works, and whether to start with Windows and check for updates. If you already use Ping Island, you only get the question about updates, once.

## 1.0.5 (2026-12-29)

- "Update now": when there is a new version, the app can download it, replace itself and restart. Only when you click it. If something goes wrong, the version you have stays.
- New About page in the settings, with the version, updates, the list of changes, the source code and the folder with your settings.

## 1.0.4 (2026-12-29)

- The router's ping is no longer in the panel by default. To have it back, switch on "Router ping" under Ping in the settings. The router is still checked for alerts and for "Where is it slow?".

## 1.0.3 (2026-12-29)

- The Wi-Fi name in the panel is no longer cut off after a letter or two when the router's ping is shown beside it. If a long name still doesn't fit, point at it to see all of it.

## 1.0.2 (2026-12-28)

- Check for updates: a card tells you when a new version is out, with a button that opens its page. Off by default; switch it on under Bar in the settings, or check by hand there.

## 1.0.1 (2026-12-27)

- Settings and history are kept in your user folder (`%LOCALAPPDATA%\Ping Island`) instead of next to the exe, so replacing or moving the app no longer loses them. Those from 1.0.0 are moved over on the first start.

## 1.0.0 (2026-12-26)

First numbered version.

- Bar and panel with ping, VPN state, location, speeds and graphs
- Alerts, daily and weekly summaries
- Speed test, outage history, "Where is it slow?" and a report file
- Several servers, 24-hour graph, VPN location comparison
- Kill switch, app access lists and leak watch
- Settings for position, screen, colours and start with Windows, in a window you can resize
