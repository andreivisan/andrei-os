#!/bin/zsh
# Builds AndreiOS, installs it as ~/Applications/AndreiOS.app and (re)starts the
# background copy. Run it again whenever the code has changed.
#
# macOS ties Full Disk Access to who signed a program. An unsigned build is a
# stranger every time; an app signed with your own certificate stays the same
# app, so you give it access once.
set -euo pipefail
cd ${0:A:h}/..

id=com.andreios.app
job=com.andreios.server
app=$HOME/Applications/AndreiOS.app
program=$app/Contents/MacOS/andrei-os
plist=$HOME/Library/LaunchAgents/$job.plist
link=$HOME/.cargo/bin/andrei-os

certificate=$(security find-identity -v -p codesigning | awk '/"(Developer ID Application|Apple Development)/ { print $2; exit }')
if [[ -z $certificate ]]; then
  print -u2 "No signing certificate found. Make a free one, then run this again:"
  print -u2 "Xcode → Settings → Accounts → your Apple ID → Manage Certificates → + → Apple Development"
  exit 1
fi

cargo build --release

# Put together and signed on the side, so a failure leaves the installed one alone.
staging=$(mktemp -d)
trap 'rm -rf $staging' EXIT
new=$staging/AndreiOS.app
mkdir -p $new/Contents/{MacOS,Resources}
cp target/release/andrei-os $new/Contents/MacOS/
cp deploy/Info.plist $new/Contents/
cp deploy/AndreiOS.icns $new/Contents/Resources/
codesign --force --timestamp=none --sign $certificate $new
codesign --verify --strict $new

running() { launchctl print gui/$UID/$job &>/dev/null }

print "Installing $app"
launchctl bootout gui/$UID/$job 2>/dev/null || true
for _ in {1..100}; do running || break; sleep 0.1; done
mkdir -p ${app:h} ${plist:h} ${link:h}
rm -rf $app
ditto $new $app
ln -sf $program $link   # for "andrei-os sync" and the like in a terminal

[[ -f $plist ]] || sed "s/YOUR_USER/$USER/g" deploy/com.andreios.server.plist > $plist
# An existing one keeps its settings (your TMDB key, say).
plutil -replace ProgramArguments -json "[\"$program\", \"serve\"]" $plist
plutil -replace AssociatedBundleIdentifiers -json "[\"$id\"]" $plist
address=$(plutil -extract EnvironmentVariables.ANDREIOS_BIND raw $plist 2>/dev/null) || address=127.0.0.1:4000

for _ in {1..20}; do
  # it refuses for a moment after the old one has stopped
  launchctl bootstrap gui/$UID $plist 2>/dev/null && break
  sleep 0.5
done
running || { print -u2 "launchd did not start it: launchctl bootstrap gui/$UID $plist"; exit 1 }

# What the background copy itself may read; this terminal may have more rights.
sync() {
  for _ in {1..100}; do curl -fs -o /dev/null http://$address/ && break; sleep 0.2; done
  curl -fsS -X POST -H 'X-Requested-With: install' http://$address/api/sync
}

answer=$(sync)
if [[ $answer == *"Full Disk Access"* ]]; then
  open "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles"
  open -R $app
  print "
One step is yours, and only this once. In System Settings → Privacy & Security →
Full Disk Access (just opened):
  1. Remove the old \"andrei-os\" with −, if it is there.
  2. Drag AndreiOS from the Finder window into the list, and switch it on."
fi
while [[ $answer == *"Full Disk Access"* ]]; do
  if [[ ! -t 0 ]]; then
    print "Then restart it: launchctl kickstart -k gui/$UID/$job"
    exit 0
  fi
  read -r "?Press Enter when it is switched on (Ctrl-C to leave it for later) "
  launchctl kickstart -k gui/$UID/$job
  sleep 1
  answer=$(sync)
  [[ $answer != *"Full Disk Access"* ]] || print "Not yet: macOS still refuses."
done

print "AndreiOS runs on http://$address and can read Notes, Reminders and Calendar."
[[ $answer == *'"errors":[]'* ]] || print "The sync had other errors, see http://$address/sync"
