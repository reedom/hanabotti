/** Makes the video from scratch: films the made-up hanabotti, and writes the MP4 and its subtitles. */
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { compose, RATE } from "./compose.ts";
import { shoot } from "./film.ts";
import { SCENES } from "./scenes.ts";
import { lay, subtitles } from "./timeline.ts";

const target = process.argv[2] ?? join(homedir(), "Movies/hanabotti");
const folder = mkdtempSync(join(tmpdir(), "hanabotti-video-"));
try {
  // Before the filming, which takes a minute.
  const text = subtitles(SCENES);
  mkdirSync(join(folder, "video"));
  const icon = join(folder, "icon.png");
  execFileSync("sips", ["-s", "format", "png", fileURLToPath(new URL("../app/AppIcon.icns", import.meta.url)), "--out", icon], { stdio: "ignore" });
  console.log("撮っている");
  const film = await shoot(folder);
  const pieces = lay(SCENES, film.parts);
  console.log("つないでいる");
  await compose(folder, icon, SCENES, pieces, film);
  const made = join(folder, "hanabotti.mp4");
  execFileSync("ffmpeg", [
    ...["-v", "error", "-framerate", String(RATE), "-i", join(folder, "video/%05d.png")],
    ...["-c:v", "libx264", "-preset", "slow", "-crf", "16", "-vf", "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p"],
    ...["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-movflags", "+faststart", made],
  ]);
  mkdirSync(target, { recursive: true });
  // The folder may be on another disk, where a rename does not reach.
  execFileSync("cp", [made, join(target, "hanabotti.new.mp4")]);
  renameSync(join(target, "hanabotti.new.mp4"), join(target, "hanabotti.mp4"));
  writeFileSync(join(target, "hanabotti.srt"), text);
  console.log(join(target, "hanabotti.mp4"));
} finally {
  rmSync(folder, { recursive: true, force: true });
}
