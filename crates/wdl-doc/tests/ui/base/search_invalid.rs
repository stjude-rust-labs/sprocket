//! Test for an invalid search query.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
use thirtyfour::By;
use thirtyfour::WebDriver;
use thirtyfour::prelude::ElementQueryable;

use crate::UiTest;
use crate::WebDriverExt;

/// The query to search for.
///
/// Pagefind falls back to the longest prefix of a term that is an indexed
/// word, so a nonsense query can still match (`does_not_exist` matches
/// "does"). No prefix of `xyzzy` is an indexed word in the `base` fixtures.
const QUERY: &str = "xyzzy";

/// Test for an invalid search query.
pub struct SearchInvalid;

#[async_trait::async_trait]
impl UiTest for SearchInvalid {
    fn name(&self) -> &'static str {
        "search_invalid"
    }

    async fn run(&self, driver: &mut WebDriver, _docs_path: &Path) -> anyhow::Result<()> {
        driver.search(QUERY).await?;

        let results = driver.find_all(By::ClassName("search-result")).await?;
        if !results.is_empty() {
            let mut titles = Vec::new();
            for result in &results {
                titles.push(result.query(By::Tag("a")).first().await?.text().await?);
            }
            bail!(
                "expected no search results for `{QUERY}`, found {} with titles {titles:?}",
                results.len()
            );
        }

        // The store shows a failed search as an empty one, so confirm with
        // Pagefind itself that the query has no hits.
        let hits = driver
            .execute(
                r#"
                const pagefind = window.Alpine.store('search').pagefind;
                return pagefind.search(arguments[0]).then((search) => search.results.length);
                "#,
                vec![serde_json::Value::from(QUERY)],
            )
            .await
            .context("expected Pagefind to complete the search")?;
        if hits.json().as_u64() != Some(0) {
            bail!(
                "expected Pagefind to return no hits for `{QUERY}`, found {}",
                hits.json()
            );
        }

        let message = driver
            .query(By::XPath(
                "//div[contains(@class,'layout__main-center-content')]//\
                 li[span[normalize-space()='No results found for']]",
            ))
            .and_displayed()
            .wait(Duration::from_secs(5), Duration::from_millis(100))
            .first()
            .await
            .context("expected the \"No results found\" message to be displayed")?;

        let text = message.text().await?;
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let expected = format!("No results found for \"{QUERY}\"");
        if text != expected {
            bail!("expected the empty-state message `{expected}`, found `{text}`");
        }

        Ok(())
    }
}
