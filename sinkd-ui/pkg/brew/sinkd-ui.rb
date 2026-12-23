# Homebrew formula (macOS). The window system is the system frameworks.
#
# head stays the git URL, because that is what brew clones.
#
#   brew install --head ./pkg/brew/sinkd-ui.rb

class SinkdUi < Formula
  desc "Desktop controller for the sinkd client"
  homepage "https://sinkd.ballast.dev"
  head "https://github.com/ballast-dev/sinkd.git", branch: "main"

  depends_on "rust" => :build
  depends_on "sinkd"

  def install
    system "cargo", "install", "--path", "sinkd-ui", *std_cargo_args
  end

  test do
    assert_predicate bin / "sinkd-ui", :exist?
  end
end
