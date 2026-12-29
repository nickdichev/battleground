// Battleground.app's executable. Opened from Finder or Spotlight, PATH is only
// the system's: add where Nix puts hc and the user's own programs, then become
// the app. Compiled, not a script: macOS takes a bundle whose executable is a
// script for an Intel app and asks for Rosetta.
#include <pwd.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(int argc, char **argv) {
  (void)argc;
  const struct passwd *pw = getpwuid(getuid());
  const char *user = pw ? pw->pw_name : "";
  const char *home = getenv("HOME");
  if (!home || !*home) home = pw ? pw->pw_dir : "";
  const char *old = getenv("PATH");
  if (!old || !*old) old = "/usr/bin:/bin:/usr/sbin:/sbin";
  char *path = NULL;
  if (asprintf(&path,
               "%s:/etc/profiles/per-user/%s/bin:%s/.nix-profile/bin:"
               "/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin",
               old, user, home) >= 0)
    setenv("PATH", path, 1);
  argv[0] = (char *)APP;
  execv(APP, argv);
  perror("battleground: " APP);
  return 127;
}
