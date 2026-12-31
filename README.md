# OpenRegions

Play SimCity (2013) regions together on the community server at openregions.org.

## First mod: MiamiCenter's big Poznań map

Eight cities in one region: one of **8 km**, four of **4 km** and three of **2 km**. An ordinary SimCity city is 2 km
wide. It is the first map mod on OpenRegions and it comes with the full download. More mods can follow.

**Download:** [full](https://github.com/AnthonyL1996/openregions/releases/download/V0.1.0/OpenRegions-0.1.0-full.zip). Downloaded it before Poznań was in it? Download it again.
Only if you keep your own Simoder (0.4.0 or newer) and don't want Poznań: [plugin](https://github.com/AnthonyL1996/openregions/releases/download/V0.1.0/OpenRegions-0.1.0-plugin.zip).

## Install

You need Windows 10 or 11, your own copy of SimCity (2013) version 10.3.6.0, started at least once, and a Discord account.

1. **Close SimCity.**
2. **Find the game folder:** in the EA app, **SimCity**, **Manage**, **View properties**, **Browse**. It holds the
   folders `SimCity` and `SimCityData`.
3. **Already have Simoder** (`SimCity\d3d9.dll` and `mods\simoder.base`)? With the full zip, move both to a folder on your
   desktop first, because two versions must not be mixed. A `d3d9.dll` from a graphics mod cannot be used together with
   Simoder.
4. **Extract the zip** into the game folder. `mods` must end up next to `SimCity` and `SimCityData`.
5. **Is the game under Program Files?** Make the folders `simoder` in the game folder and `cache` in `mods`, if they are
   not there. For each: right-click, **Properties**, **Security**, **Edit**, **Users**, tick **Modify**, **OK** twice.
6. **Start SimCity**, open **Mods**, **Native DLLs**, and approve **OpenRegions**. In **Mods**, also switch on the map
   `simoder.poznan-metropolitan-area`. If Simoder offers an update, say no. It is a program that runs inside the game,
   and other mods can read your OpenRegions login, so only use mods you trust.
7. **Close SimCity and start it again.** The map is made ready from your own game, which can take a minute.
8. **Log in:** click **Log in with Discord** in SimCity's start window, log in in your browser, go back to SimCity and
   click **Play**.

`READ ME.txt` in the folder `OpenRegions` of the zip has every step, also for a new version and for removing the mod.

While you play, click **Save to server** under **Options** before you leave a city, and wait until it has finished.

**Already have the mod, or want to remove it?** Don't delete anything before all your cities are sent. Follow
`READ ME.txt`.

## More

- [What the mod does on your PC and what it sends](DEVELOPING.md#what-it-does-on-your-pc)
- [Source code and building](DEVELOPING.md)
- [Credits: the projects and libraries we use](THIRD-PARTY-NOTICES.md)
- The Poznań map is made by MiamiCenter. Map data © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright).
- Unofficial fan project, not made by or connected with Electronic Arts or Maxis. No game files are included.
