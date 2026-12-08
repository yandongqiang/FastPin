//! 下载目标与主机白名单（纯逻辑，Linux harness 直接编译）。

/// 一个要下载的文件：写死的文件名、字节数和 SHA-256，下载源按顺序尝试。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteFile {
    pub file_name: &'static str,
    /// 要下载的字节数。`range_prefix` 为真时是「远端文件开头这么多字节」。
    pub size: u64,
    /// 小写十六进制 SHA-256（`range_prefix` 时是这段前缀的哈希）。
    pub sha256: &'static str,
    /// HTTPS 下载地址，按顺序尝试；每一跳都走主机白名单。
    pub urls: &'static [&'static str],
    /// 只下载远端文件的前 `size` 字节（`Range: bytes=0-<size-1>`）。服务器不支持
    /// Range（回 200）时报 `fetch::PREFIX_UNSUPPORTED`，由调用方改下整个文件。
    pub range_prefix: bool,
}

/// 下载可以去的主机组。最终以写死的 SHA-256 为准，白名单是纵深防御。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hosts {
    /// Hugging Face（`huggingface.co` 302 到区域 CDN，实测 `us.aws.cdn.hf.co`）+ GitHub。
    HuggingFaceAndGitHub,
    /// 只有 GitHub release（跳到 `*.githubusercontent.com`）。
    GitHub,
}

fn github_host(host: &str) -> bool {
    host == "github.com" || host.ends_with(".githubusercontent.com")
}

impl Hosts {
    pub fn allows(self, host: &str) -> bool {
        match self {
            Self::GitHub => github_host(host),
            Self::HuggingFaceAndGitHub => {
                host == "huggingface.co"
                    || host.ends_with(".huggingface.co")
                    || host.ends_with(".hf.co")
                    || github_host(host)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_groups_are_strict() {
        let hf = Hosts::HuggingFaceAndGitHub;
        assert!(hf.allows("huggingface.co"));
        assert!(hf.allows("us.aws.cdn.hf.co"));
        assert!(hf.allows("cas-bridge.xethub.hf.co"));
        assert!(hf.allows("github.com"));
        assert!(hf.allows("release-assets.githubusercontent.com"));
        assert!(!hf.allows("hf.co.evil.com"));
        assert!(!hf.allows("evilhuggingface.co"));
        assert!(!hf.allows("modelscope.cn"));
        let gh = Hosts::GitHub;
        assert!(gh.allows("github.com"));
        assert!(gh.allows("release-assets.githubusercontent.com"));
        assert!(!gh.allows("huggingface.co"));
        assert!(!gh.allows("us.aws.cdn.hf.co"));
        assert!(!gh.allows("github.com.evil.com"));
        assert!(!gh.allows("evilgithubusercontent.com"));
    }
}
