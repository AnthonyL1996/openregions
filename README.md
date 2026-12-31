# OpenRegions

Play SimCity (2013) regions together on the community server at openregions.org.

**Download:** [full](https://github.com/AnthonyL1996/openregions/releases/download/V0.1.0/OpenRegions-0.1.0-full.zip) (includes Simoder) or [plugin](https://github.com/AnthonyL1996/openregions/releases/download/V0.1.0/OpenRegions-0.1.0-plugin.zip) (you use Simoder already). Step 3 says which one.

## Install

You need Windows 10 or 11, your own copy of SimCity (2013) version 10.3.6.0, started at least once, and a Discord account.

1. **Close SimCity.**
2. **Find the game folder:** in the EA app, **SimCity**, **Manage**, **View properties**, **Browse**. It holds the
   folders `SimCity` and `SimCityData`.
3. **Look for Simoder**, the mod loader: a file `SimCity\d3d9.dll` or a folder `mods\simoder.base`. If you find neither,
   take the zip with **"full"** in its name. It includes Simoder 0.4.0. If you use Simoder, take the one with **"plugin"** in its name, and update
   [Simoder](https://github.com/SimCity13-Modders/Simoder/releases) and [Simoder-Base](https://github.com/SimCity13-Modders/Simoder-Base/releases) first if they are older than 0.4.0. A `d3d9.dll` from a graphics mod cannot be used together with Simoder.
4. **Download that zip** and extract it into the game folder. Get it only from the links on this page. With
   the "full" zip, if Windows says files are already there, click **Cancel** and do step 3 again. Afterwards `mods` must
   be next to `SimCity` and `SimCityData`, not inside a new folder.
5. **Is the game under Program Files?** Then make a folder `simoder` in the game folder, if there is none. Right-click
   it, **Properties**, **Security**, **Edit**, click **Users**, tick **Modify** under Allow, and click **OK** twice.
   Without this, OpenRegions cannot be approved. Do it for that one folder only.
6. **Start SimCity**, open **Mods**, then **Native DLLs**, and approve **OpenRegions**. It is a program that runs inside
   the game, and other mods can read your OpenRegions login, so only use mods you trust. Close SimCity and start it again.
7. **Log in:** click **Log in with Discord** in SimCity's start window, log in in your browser, go back to SimCity and
   click **Play**. The server is built into the download, so you don't type an address.

`READ ME.txt` in the folder `OpenRegions` of the zip has every step, also for a new version and for removing the mod.

While you play, click **Save to server** under **Options** before you leave a city, and wait until it has finished.

**Already have the mod, or want to remove it?** Don't delete anything before all your cities are sent. Follow
`READ ME.txt`.

## More

- [What the mod does on your PC and what it sends](DEVELOPING.md#what-it-does-on-your-pc)
- [Source code and building](DEVELOPING.md)
- [Credits: the projects and libraries we use](THIRD-PARTY-NOTICES.md)
- Unofficial fan project, not made by or connected with Electronic Arts or Maxis. No game files are included.
