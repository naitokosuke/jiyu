class Jiyu < Formula
  desc "Stable, named HTTPS URLs for every dev server across Git worktrees"
  homepage "https://github.com/naitokosuke/jiyu"
  url "https://github.com/naitokosuke/jiyu/releases/download/v0.1.1/jiyu-aarch64-apple-darwin.tar.gz"
  sha256 "d9a334cd71fe86395e27aa161646fa59d223a6a703a64e2188f694b41a0bbb45"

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
