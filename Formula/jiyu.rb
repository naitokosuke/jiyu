class Jiyu < Formula
  desc "Stable, named HTTPS URLs for every dev server across Git worktrees"
  homepage "https://github.com/naitokosuke/jiyu"
  url "https://github.com/naitokosuke/jiyu/releases/download/v0.1.0/jiyu-aarch64-apple-darwin.tar.gz"
  version "0.1.0"
  sha256 "1048d96e85b1d899b19f61b646ce4561f48772889c77b1c5d06c72daa4e2a8ca"

  depends_on arch: :arm64
  depends_on :macos

  def install
    bin.install "jiyu"
  end

  def caveats
    <<~EOS
      Run `jiyu init` once to trust jiyu's CA and start it at login.
    EOS
  end

  test do
    assert_match "jiyu #{version}", shell_output("#{bin}/jiyu --version")
  end
end
