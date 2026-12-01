//! 轻量 LaTeX 预览：把常见数学命令转成 Unicode 近似显示，便于在编辑器里
//! 快速核对分数、上下标和符号。它不是完整的 TeX 排版引擎；复杂公式请以
//! 目标编辑器的渲染结果为准（snow-shot 使用 MicroTeX，这里没有该渲染器）。

use std::collections::HashMap;

fn command_map() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("alpha", "α"),
        ("beta", "β"),
        ("gamma", "γ"),
        ("delta", "δ"),
        ("epsilon", "ε"),
        ("theta", "θ"),
        ("lambda", "λ"),
        ("mu", "μ"),
        ("pi", "π"),
        ("sigma", "σ"),
        ("tau", "τ"),
        ("phi", "φ"),
        ("omega", "ω"),
        ("Gamma", "Γ"),
        ("Delta", "Δ"),
        ("Theta", "Θ"),
        ("Lambda", "Λ"),
        ("Pi", "Π"),
        ("Sigma", "Σ"),
        ("Phi", "Φ"),
        ("Omega", "Ω"),
        ("sum", "∑"),
        ("prod", "∏"),
        ("int", "∫"),
        ("infty", "∞"),
        ("partial", "∂"),
        ("nabla", "∇"),
        ("times", "×"),
        ("cdot", "·"),
        ("pm", "±"),
        ("mp", "∓"),
        ("leq", "≤"),
        ("geq", "≥"),
        ("neq", "≠"),
        ("approx", "≈"),
        ("equiv", "≡"),
        ("to", "→"),
        ("leftarrow", "←"),
        ("Rightarrow", "⇒"),
        ("forall", "∀"),
        ("exists", "∃"),
        ("in", "∈"),
        ("notin", "∉"),
        ("subset", "⊂"),
        ("cup", "∪"),
        ("cap", "∩"),
        ("emptyset", "∅"),
        ("angle", "∠"),
        ("degree", "°"),
        ("ell", "ℓ"),
        ("hbar", "ℏ"),
        ("Re", "ℝ"),
        ("mathbb", ""),
        ("mathrm", ""),
        ("mathbf", ""),
        ("operatorname", ""),
    ])
}

fn superscript(c: char) -> Option<char> {
    match c {
        '0'..='9' | 'a'..='z' | 'A'..='Z' => {
            "⁰¹²³⁴⁵⁶⁷⁸⁹ᵃᵇᶜᵈᵉᶠᵍʰⁱʲᵏˡᵐⁿᵒᵖᵠʳˢᵗᵘᵛʷˣʸᶻ".chars().nth(match c {
                '0'..='9' => c as usize - '0' as usize,
                'a'..='z' => 10 + c as usize - 'a' as usize,
                _ => 10 + c as usize - 'A' as usize,
            })
        }
        '+' => Some('⁺'),
        '-' => Some('⁻'),
        '=' => Some('⁼'),
        '(' => Some('⁽'),
        ')' => Some('⁾'),
        _ => None,
    }
}

fn subscript(c: char) -> Option<char> {
    match c {
        '0'..='9' => "₀₁₂₃₄₅₆₇₈₉".chars().nth(c as usize - '0' as usize),
        'a' => Some('ₐ'),
        'b' => Some('ᵦ'),
        'e' => Some('ₑ'),
        'h' => Some('ₕ'),
        'i' => Some('ᵢ'),
        'j' => Some('ⱼ'),
        'k' => Some('ₖ'),
        'l' => Some('ₗ'),
        'm' => Some('ₘ'),
        'n' => Some('ₙ'),
        'o' => Some('ₒ'),
        'p' => Some('ₚ'),
        'r' => Some('ᵣ'),
        's' => Some('ₛ'),
        't' => Some('ₜ'),
        'u' => Some('ᵤ'),
        'v' => Some('ᵥ'),
        'x' => Some('ₓ'),
        '+' => Some('₊'),
        '-' => Some('₋'),
        '=' => Some('₌'),
        '(' => Some('₍'),
        ')' => Some('₎'),
        _ => None,
    }
}

/// 取 `{...}` 的内容；`i` 指向 `{`，返回 (内容, 结束位置)。
fn group(source: &str, i: usize) -> Option<(&str, usize)> {
    let bytes = source.as_bytes();
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    let mut depth = 1;
    let mut j = i + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&source[i + 1..j], j + 1));
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

fn render_inner(source: &str) -> String {
    let map = command_map();
    let bytes = source.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '\\' && i + 1 < bytes.len() {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && (bytes[j] as char).is_ascii_alphabetic() {
                j += 1;
            }
            let cmd = &source[start..j];
            if cmd.is_empty() {
                // \\ 是换行，\( \) \[ \] 是数学定界符；其余转义取字符本身。
                let next = bytes[start] as char;
                match next {
                    '\\' => out.push('\n'),
                    '(' | ')' | '[' | ']' | '$' | '{' | '}' => {}
                    _ => out.push(next),
                }
                i = start + 1;
                continue;
            }
            if cmd == "frac" && bytes.get(j) == Some(&b'{') {
                if let Some((num, after_num)) = group(source, j) {
                    if let Some((den, after_den)) = group(source, after_num) {
                        out.push('(');
                        out.push_str(&render_inner(num));
                        out.push_str(")/(");
                        out.push_str(&render_inner(den));
                        out.push(')');
                        i = after_den;
                        continue;
                    }
                }
            }
            if cmd == "sqrt" && bytes.get(j) == Some(&b'{') {
                if let Some((inner, after)) = group(source, j) {
                    out.push('√');
                    out.push('(');
                    out.push_str(&render_inner(inner));
                    out.push(')');
                    i = after;
                    continue;
                }
            }
            if matches!(
                cmd,
                "text" | "mbox" | "operatorname" | "mathbb" | "mathrm" | "mathbf"
            ) && bytes.get(j) == Some(&b'{')
            {
                if let Some((inner, after)) = group(source, j) {
                    out.push_str(&render_inner(inner));
                    i = after;
                    continue;
                }
            }
            out.push_str(map.get(cmd).copied().unwrap_or(cmd));
            i = j;
            continue;
        }
        if (c == '^' || c == '_') && i + 1 < bytes.len() {
            let (inner, after) = if bytes[i + 1] == b'{' {
                match group(source, i + 1) {
                    Some(v) => v,
                    None => (&source[i + 1..i + 2], i + 2),
                }
            } else {
                (&source[i + 1..i + 2], i + 2)
            };
            let convert = if c == '^' { superscript } else { subscript };
            for ch in inner.chars() {
                if let Some(mapped) = convert(ch) {
                    out.push(mapped);
                } else {
                    out.push(ch);
                }
            }
            i = after;
            continue;
        }
        if c == '{' || c == '}' {
            i += 1;
            continue;
        }
        if c == '&' {
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// 生成用于编辑器右侧的近似预览文本。
pub fn preview(source: &str) -> String {
    let s = source.trim();
    let rendered = render_inner(s);
    let lines: Vec<&str> = rendered
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_fractions_roots_and_greek_letters() {
        let p = preview(r#"\frac{\alpha}{2}+\sqrt{x^2}"#);
        assert!(p.contains("(α)/(2)"), "{p}");
        assert!(p.contains("√"), "{p}");
        assert!(p.contains("²"), "{p}");
    }

    #[test]
    fn renders_common_sums_and_text() {
        let p = preview(r#"\sum_{i=1}^{n}i = \text{total}"#);
        assert!(p.contains("∑"), "{p}");
        assert!(p.contains("ᵢ"), "{p}");
        assert!(p.contains("ⁿ"), "{p}");
        assert!(p.contains("total"), "{p}");
    }
}
