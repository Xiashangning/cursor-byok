use super::*;

#[tokio::test]
async fn reads_cursor_screenshot_with_its_actual_content_type() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join("cursor/screenshots");
    let nested = root.join("nested");
    tokio::fs::create_dir_all(&nested).await.unwrap();
    let image = nested.join("page.png");
    image::RgbImage::new(1, 1).save(&image).unwrap();
    let expected = tokio::fs::read(&image).await.unwrap();

    let response = read_screenshot(&root, &image).await.unwrap();

    assert_eq!(response.content_type, "image/png");
    assert_eq!(response.content, expected);
}

#[tokio::test]
async fn rejects_missing_files_and_paths_outside_the_screenshot_directory() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join("cursor/screenshots");
    tokio::fs::create_dir_all(&root).await.unwrap();
    let outside = workspace.path().join("outside.png");
    image::RgbImage::new(1, 1).save(&outside).unwrap();

    for path in [&outside, &root.join("missing.png")] {
        let error = read_screenshot(&root, path).await.err().unwrap();
        assert!(matches!(error, Error::Protocol(_)));
    }
    #[cfg(unix)]
    {
        let link = root.join("link.png");
        tokio::fs::symlink(&outside, &link).await.unwrap();
        assert!(read_screenshot(&root, &link).await.is_err());
    }
}
