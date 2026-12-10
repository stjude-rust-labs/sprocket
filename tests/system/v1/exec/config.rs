//! Server configuration validation tests.

use std::path::PathBuf;

use anyhow::Result;
use sprocket::ServerConfig;
use tempfile::TempDir;
use url::Url;
use wdl::engine::EngineConfig;
use wdl::engine::EvaluationConfig;

async fn make_config(
    output_dir: PathBuf,
    allowed_file_paths: Vec<PathBuf>,
    allowed_urls: Vec<Url>,
    max_concurrent_runs: Option<usize>,
) -> Result<(ServerConfig, EvaluationConfig)> {
    let mut server_config = ServerConfig {
        allowed_file_paths,
        allowed_urls,
        max_concurrent_runs: max_concurrent_runs.into(),
        ..Default::default()
    };
    let evaluation_config = EvaluationConfig {
        engine: EngineConfig {
            output_dir,
            ..Default::default()
        },
        ..Default::default()
    };
    server_config.validate()?;
    evaluation_config.validate().await.unwrap();
    Ok((server_config, evaluation_config))
}

#[tokio::test]
async fn validate_canonicalizes_allowed_file_paths() -> Result<()> {
    let temp = TempDir::new()?;
    let temp_path = temp.path();

    // Create a subdirectory
    let subdir = temp_path.join("subdir");
    std::fs::create_dir(&subdir)?;

    // Use a relative path with `..` that resolves to the subdirectory
    let relative_path = subdir.join("..").join("subdir");

    let (server_config, _eval_config) = make_config(
        temp_path.to_path_buf(),
        vec![relative_path.clone()],
        vec![],
        None,
    )
    .await
    .unwrap();

    // After validation, path should be canonical (absolute with no `.` or `..`)
    assert_eq!(server_config.allowed_file_paths.len(), 1);
    let canonical = &server_config.allowed_file_paths[0];
    assert!(canonical.is_absolute());
    assert_eq!(canonical, &subdir.canonicalize()?);
    assert!(!canonical.to_string_lossy().contains(".."));

    Ok(())
}

#[tokio::test]
async fn validate_deduplicates_file_paths() -> Result<()> {
    let temp = TempDir::new()?;
    let temp_path = temp.path();

    let subdir = temp_path.join("subdir");
    std::fs::create_dir(&subdir)?;

    // Add the same path twice
    let (server_config, _eval_config) = make_config(
        temp_path.to_path_buf(),
        vec![subdir.clone(), subdir.clone()],
        vec![],
        None,
    )
    .await
    .unwrap();

    // Should be deduplicated
    assert_eq!(server_config.allowed_file_paths.len(), 1);

    Ok(())
}

#[tokio::test]
async fn validate_sorts_file_paths() -> Result<()> {
    let temp = TempDir::new()?;
    let temp_path = temp.path();

    let dir_a = temp_path.join("a");
    let dir_b = temp_path.join("b");
    let dir_c = temp_path.join("c");

    std::fs::create_dir(&dir_a)?;
    std::fs::create_dir(&dir_b)?;
    std::fs::create_dir(&dir_c)?;

    // Add paths in reverse order
    let (server_config, _eval_config) = make_config(
        temp_path.to_path_buf(),
        vec![dir_c.clone(), dir_a.clone(), dir_b.clone()],
        vec![],
        None,
    )
    .await
    .unwrap();

    // Should be sorted
    assert_eq!(server_config.allowed_file_paths.len(), 3);
    assert_eq!(server_config.allowed_file_paths[0], dir_a.canonicalize()?);
    assert_eq!(server_config.allowed_file_paths[1], dir_b.canonicalize()?);
    assert_eq!(server_config.allowed_file_paths[2], dir_c.canonicalize()?);

    Ok(())
}

#[tokio::test]
async fn validate_deduplicates_urls() {
    let (server_config, _eval_config) = make_config(
        "./out".into(),
        vec![],
        vec![
            "https://example.com/".parse().unwrap(),
            "https://example.com/".parse().unwrap(),
        ],
        None,
    )
    .await
    .unwrap();

    // Should be deduplicated
    assert_eq!(server_config.allowed_urls.len(), 1);
}

#[tokio::test]
async fn validate_sorts_urls() {
    let (server_config, _eval_config) = make_config(
        "./out".into(),
        vec![],
        vec![
            "https://zzz.com/".parse().unwrap(),
            "https://aaa.com/".parse().unwrap(),
            "https://mmm.com/".parse().unwrap(),
        ],
        None,
    )
    .await
    .unwrap();

    // Should be sorted
    assert_eq!(server_config.allowed_urls.len(), 3);
    assert_eq!(server_config.allowed_urls[0].as_str(), "https://aaa.com/");
    assert_eq!(server_config.allowed_urls[1].as_str(), "https://mmm.com/");
    assert_eq!(server_config.allowed_urls[2].as_str(), "https://zzz.com/");
}

#[tokio::test]
async fn validate_rejects_invalid_url_malformed() {
    let result = make_config(
        "./out".into(),
        vec![],
        vec!["data:text/plain,Hello?World".parse().unwrap()],
        None,
    )
    .await;

    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(err_msg.contains("invalid URL"));
}

#[tokio::test]
async fn validate_rejects_nonexistent_file_path() {
    let result = make_config(
        "./out".into(),
        vec!["/this/path/does/not/exist/sprocket-test-nonexistent".into()],
        vec![],
        None,
    )
    .await;

    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(err_msg.contains("failed to canonicalize"));
}

#[tokio::test]
async fn validate_with_empty_allowed_paths() {
    let result = make_config("./out".into(), vec![], vec![], None).await;

    assert!(result.is_ok());
}

#[tokio::test]
async fn validate_with_empty_allowed_urls() -> Result<()> {
    let temp = TempDir::new()?;
    let temp_path = temp.path();

    let result = make_config(
        temp_path.to_path_buf(),
        vec![temp_path.to_path_buf()],
        vec![],
        None,
    )
    .await;
    assert!(result.is_ok());

    Ok(())
}

#[tokio::test]
async fn validate_handles_overlapping_file_paths() -> Result<()> {
    let temp = TempDir::new()?;
    let temp_path = temp.path();

    let parent = temp_path.join("parent");
    let child = parent.join("child");

    std::fs::create_dir(&parent)?;
    std::fs::create_dir(&child)?;

    let result = make_config(
        temp_path.to_path_buf(),
        vec![parent.clone(), child.clone()],
        vec![],
        None,
    )
    .await;

    // Both should be kept (overlapping paths are not deduplicated)
    assert_eq!(result?.0.allowed_file_paths.len(), 2);

    Ok(())
}

#[tokio::test]
async fn validate_deduplicates_equivalent_paths() -> Result<()> {
    let temp = TempDir::new()?;
    let temp_path = temp.path();

    let subdir = temp_path.join("subdir");
    std::fs::create_dir(&subdir)?;

    // Same path via different routes (. and ..)
    let path1 = subdir.clone();
    let path2 = subdir.join(".").join("..");
    let path2 = path2.join("subdir");

    let result = make_config(temp_path.to_path_buf(), vec![path1, path2], vec![], None).await;

    // Should be deduplicated after canonicalization
    assert_eq!(result?.0.allowed_file_paths.len(), 1);

    Ok(())
}

#[tokio::test]
async fn validate_handles_trailing_slash_in_paths() -> Result<()> {
    let temp = TempDir::new()?;
    let temp_path = temp.path();

    let subdir = temp_path.join("subdir");
    std::fs::create_dir(&subdir)?;

    // PathBuf doesn't actually store trailing slashes, so this test just
    // verifies that paths work correctly
    let result = make_config(temp_path.to_path_buf(), vec![subdir.clone()], vec![], None).await;

    assert_eq!(result?.0.allowed_file_paths.len(), 1);

    Ok(())
}
