cask "rusty-teams" do
  version "0.13.0"
  sha256 "a6ea2a4a6b7982e9c8fd02822bc5d459f0fbdaae45851cda2c5e305abca46a31"

  url "https://github.com/danieldaeschle/rusty-teams/releases/download/v#{version}/rusty-teams-#{version}-macos-arm64.zip"
  name "Rusty Teams"
  desc "Native Microsoft Teams chat client"
  homepage "https://rusty-teams.app/"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :arm64
  depends_on macos: :sonoma

  app "Rusty Teams.app"

  uninstall quit: [
    "app.rusty-teams.teams",
    "org.rusty-teams.teams",
  ]

  zap trash: [
        "~/.rusty-teams/answer",
        "~/Library/Application Support/autostart/rusty-teams*.desktop",
        "~/Library/Application Support/ms-teams-linux*",
        "~/Library/Application Support/rusty-teams-*",
        "~/Library/Application Support/RustyTeams*",
        "~/Library/Caches/ms-teams-linux*",
        "~/Library/Caches/RustyTeams*",
        "~/Library/LaunchAgents/app.rusty-teams.teams*.plist",
        "~/Library/Preferences/app.rusty-teams.teams.plist",
        "~/Library/Preferences/org.rusty-teams.teams.plist",
      ],
      rmdir: [
        "~/.rusty-teams",
        "~/Library/Application Support/autostart",
      ]
end
