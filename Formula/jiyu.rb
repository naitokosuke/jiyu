class Jiyu < Formula
  desc "Stable, named HTTPS URLs for every dev server across Git worktrees"
  homepage "https://github.com/naitokosuke/jiyu"
  url "https://github.com/naitokosuke/jiyu/releases/download/v0.2.0/jiyu-aarch64-apple-darwin.tar.gz"
  sha256 "beafaea3c646a698a0083ce51c318f02c918ac4d34f688c19ad2f7323652c5c2"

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
