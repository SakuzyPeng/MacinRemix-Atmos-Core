//! Shared inference policy for execution, dry runs and model diagnostics.
use anyhow::{Result, ensure};
use mr_spec::Request;
use serde_json::{Value, json};

fn validate(r: &Request, v: &Value) -> Result<()> {
    let requested = r.get("device").unwrap_or("auto");
    let device = v["device"].as_str().unwrap_or_default();
    let fallback = requested == "auto" && device == "cpu";
    let backend = match device {
        "mlx" => "mlx_full",
        "cuda" | "rocm" | "mps" | "cpu" => "torch",
        _ => anyhow::bail!("unknown inference device"),
    };
    ensure!(
        v["requested_device"] == requested
            && (requested == "auto" || device == requested)
            && (!fallback || r.has("allow-cpu-fallback"))
            && v["cpu_fallback"] == fallback
            && v["backend"] == backend
            && v["precision"] == "float32",
        "inference device or precision mismatch"
    );
    Ok(())
}

pub fn worker(r: &Request, mut q: Value) -> Result<Value> {
    let requested = r.get("device").unwrap_or("auto");
    let allow_cpu = r.has("allow-cpu-fallback");
    ensure!(
        !allow_cpu || requested == "auto",
        "--allow-cpu-fallback requires --device auto"
    );
    q["device"] = requested.into();
    q["allow_cpu_fallback"] = allow_cpu.into();
    let audio = matches!(q["cmd"].as_str(), Some("separate" | "restore"));
    let start = (audio && mr_io::profile::enabled()).then(|| {
        q["_profile"] = true.into();
        std::time::Instant::now()
    });
    let mut result = mr_io::worker(&r.work()?, q)?;
    if let Some(details) = result.as_object_mut().and_then(|v| v.remove("_worker_ms"))
        && let Some(start) = start
    {
        mr_io::profile::worker(
            result["model"].as_str().unwrap_or("unknown"),
            start.elapsed().as_secs_f64() * 1000.,
            details,
        );
    }
    if audio {
        validate(r, &result)?;
        ensure!(
            result["forward_calls"].as_u64().is_some_and(|n| n > 0),
            "no network forward recorded"
        );
    } else {
        validate(r, &result["inference"])?;
    }
    Ok(result)
}

/// Verify both hashes and runtime without loading a model or staging output.
pub fn preflight(r: &Request, names: &[&str]) -> Result<Value> {
    let mut info = worker(r, json!({"cmd":"models verify","inputs":names,"opts":{}}))?;
    info["dry_run"] = true.into();
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_requires_an_explicit_choice() {
        let mut r = Request::default();
        let mut result = json!({"requested_device":"auto","device":"cpu","backend":"torch",
            "precision":"float32","cpu_fallback":true});
        assert!(validate(&r, &result).is_err());
        r.opts.insert("allow-cpu-fallback".into(), "true".into());
        assert!(validate(&r, &result).is_ok());
        r.opts.clear();
        r.opts.insert("device".into(), "cpu".into());
        result["requested_device"] = "cpu".into();
        result["cpu_fallback"] = false.into();
        assert!(validate(&r, &result).is_ok());
        r.opts.insert("device".into(), "cuda".into());
        result["requested_device"] = "cuda".into();
        assert!(validate(&r, &result).is_err());
    }
}
