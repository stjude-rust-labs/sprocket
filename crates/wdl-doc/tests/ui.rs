//! `wdl-doc` UI tests
//!
//! The runner will search the `./ui` directory for test files.
//!
//! Each test file is expected to contain a single `UiTest`, which will also
//! need to be added to the list in `all_tests()`.

#[path = "ui/base/mod.rs"]
mod base;
#[path = "ui/custom_logo/mod.rs"]
mod custom_logo;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::net::SocketAddr;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::Context;
use anyhow::anyhow;
use anyhow::bail;
use axum::Router;
use axum::routing::get_service;
use colored::Colorize;
use libtest_mimic::Trial;
use tempfile::TempDir;
use thirtyfour::By;
use thirtyfour::ChromiumLikeCapabilities;
use thirtyfour::DesiredCapabilities;
use thirtyfour::WebDriver;
use thirtyfour::WindowHandle;
use thirtyfour::prelude::ElementQueryable;
use thirtyfour::prelude::WebDriverResult;
use tokio::runtime::Runtime;
use tokio::sync::Mutex;
use tokio::sync::OnceCell;
use tokio::task::JoinSet;
use wdl_analysis::Config as AnalysisConfig;
use wdl_doc::Config as DocConfig;

/// Extension trait for [`WebDriver`]s.
pub trait WebDriverExt {
    /// Get a string value from `localStorage`.
    fn localstorage(
        &self,
        key: impl AsRef<str> + Send,
    ) -> impl Future<Output = WebDriverResult<Option<String>>> + Send;

    /// Type `input` into the search box and wait for the resulting search to
    /// finish.
    fn search(
        &self,
        input: impl AsRef<str> + Send,
    ) -> impl Future<Output = anyhow::Result<()>> + Send;
}

impl WebDriverExt for WebDriver {
    async fn localstorage(&self, key: impl AsRef<str>) -> WebDriverResult<Option<String>> {
        let script = format!("return window.localStorage.getItem('{}');", key.as_ref());
        let ret = self.execute(script, []).await?;
        if ret.json().is_null() {
            return Ok(None);
        }

        ret.convert()
    }

    async fn search(&self, input: impl AsRef<str> + Send) -> anyhow::Result<()> {
        let input = input.as_ref();
        let searchbox = self
            .query(By::Id("searchbox"))
            .wait(Duration::from_secs(10), Duration::from_millis(100))
            .first()
            .await?;
        searchbox.send_keys(input).await?;

        // The search box updates the store after a debounce, so wait until the
        // store holds the query and is not loading. `pagefind` must be
        // non-null too: the store only registers its search effect once
        // Pagefind has loaded, so before then no search runs at all.
        let script = r#"
            const store = window.Alpine && window.Alpine.store('search');
            return !!store
                && store.pagefind !== null
                && store.query === arguments[0]
                && store.loading === false;
        "#;
        for _ in 0..100 {
            let ret = self
                .execute(script, vec![serde_json::Value::from(input)])
                .await?;
            if ret.json().as_bool() == Some(true) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        bail!("search for `{input}` did not settle within 10 seconds")
    }
}

/// A `wdl-doc` UI test.
#[async_trait::async_trait]
pub trait UiTest: Send + Sync {
    /// The name of the test (the file name without the extension).
    fn name(&self) -> &'static str;
    /// Execute the UI test.
    ///
    /// By default, the `driver` will be navigated to the workspace index page.
    async fn run(&self, driver: &mut WebDriver, docs_path: &Path) -> anyhow::Result<()>;
    /// Alter the [`DocConfig`] before generating the documentation for this
    /// test.
    fn setup_config(&self, config: DocConfig, _workspace_dir: &Path) -> DocConfig {
        config
    }
}

/// Map of test name -> test implementation
pub type TestMap = HashMap<&'static str, Arc<dyn UiTest>>;

/// Map of test category -> TestMap
static TEST_CATEGORIES: LazyLock<HashMap<&'static str, TestMap>> = LazyLock::new(|| {
    let mut categories = HashMap::new();
    categories.extend([
        ("base", base::all_tests()),
        ("custom_logo", custom_logo::all_tests()),
    ]);
    categories
});

/// A UI test instance.
#[derive(Clone)]
struct Test {
    /// The category the test lives in.
    category: String,
    /// The name of the test.
    name: String,
    /// The actual test implementation.
    test_impl: Arc<dyn UiTest>,
}

impl Test {
    /// A unique identifier for the test.
    fn id(&self) -> String {
        format!("{}_{}", self.category, self.name)
    }
}

/// Finds all UI tests.
fn find_tests() -> anyhow::Result<Vec<Test>> {
    let ui_tests_dir = Path::new("tests").join("ui");
    let mut found = Vec::new();

    for entry in ui_tests_dir.read_dir()? {
        let entry = entry.context("failed to read directory")?;
        let category_path = entry.path();
        if !category_path.is_dir() {
            continue;
        }

        let category_name = category_path
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        if !TEST_CATEGORIES.contains_key(&*category_name) {
            continue;
        }
        let category_map = TEST_CATEGORIES.get(&*category_name).unwrap();

        for test_entry in category_path.read_dir()? {
            let test_entry = test_entry?;
            let test_path = test_entry.path();

            if test_path.is_dir() || test_path.extension().and_then(OsStr::to_str) != Some("rs") {
                continue;
            }

            let test_name = test_path
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .into_owned();

            if test_name == "mod" {
                continue;
            }

            let Some(test_impl) = category_map.get(&*test_name).cloned() else {
                bail!(
                    "no test found for file {}. Was it added to `all_tests()`?",
                    test_path.display()
                );
            };

            found.push(Test {
                category: category_name.clone(),
                name: test_name,
                test_impl,
            });
        }
    }
    Ok(found)
}

/// Generates the documentation for all test instances.
async fn generate_docs(tests: &[Test], tmp_dir: &Path) -> anyhow::Result<()> {
    let mut set = JoinSet::new();

    let ui_tests_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("ui");

    for test in tests {
        let id = test.id();
        let category_root = ui_tests_root.join(&test.category);
        let output_dir = tmp_dir.join(&id).join("docs");
        let assets_dir = category_root.join("assets");

        let config = test.test_impl.setup_config(
            DocConfig::new(AnalysisConfig::default(), &assets_dir, &output_dir),
            &assets_dir,
        );

        set.spawn(async move {
            tracing::info!("Generating docs for test '{id}'");
            wdl_doc::document_workspace(config).await
        });
    }

    while let Some(res) = set.join_next().await {
        res??;
    }

    Ok(())
}

/// Setup a web server to serve the test docs.
async fn start_web_server(tmp_dir: &Path) -> anyhow::Result<SocketAddr> {
    let listener = tokio::net::TcpListener::bind("localhost:0").await?;
    let addr = listener.local_addr()?;

    let router = Router::new().fallback_service(get_service(
        tower_http::services::ServeDir::new(tmp_dir).append_index_html_on_directories(true),
    ));

    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, router).await {
            tracing::error!("Web server failed: {e}");
        }
    });

    tracing::info!("Web server listening at http://{addr}");
    Ok(addr)
}

// TODO: Figure out why tests fail on platforms other than Linux
/// Whether the browser should be run in headless mode.
fn should_run_headless() -> bool {
    std::env::var("IN_CI").is_ok() || std::env::var("HEADLESS").is_ok()
}

/// Configure and run the webdriver process.
async fn setup_webdriver() -> anyhow::Result<WebDriver> {
    const MAX_ATTEMPTS: usize = 3;

    let mut caps = DesiredCapabilities::chrome();
    if should_run_headless() {
        caps.add_arg("--headless=new")?;
        caps.add_arg("--no-sandbox")?;
        caps.add_arg("--disable-dev-shm-usage")?;
        caps.add_arg("--disable-gpu")?;
    }

    tracing::info!("Starting webdriver process...");

    let mut attempt = 1;
    let driver = loop {
        match WebDriver::managed(caps.clone()).await {
            Ok(driver) => break driver,
            Err(error) if attempt < MAX_ATTEMPTS => {
                tracing::warn!(
                    attempt,
                    error = %error,
                    "failed to start webdriver process; retrying"
                );
                attempt += 1;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(error) => {
                return Err(error).context("failed to start web driver process");
            }
        }
    };
    driver.fullscreen_window().await?;

    Ok(driver)
}

/// Global state shared between all UI tests.
#[derive(Clone)]
enum GlobalState {
    /// The state was initialized successfully.
    Ready(Arc<DriverContext>),
    /// The state failed initialization.
    Failed(Arc<anyhow::Error>),
}

/// The webdriver handle and its surrounding context.
#[derive(Debug)]
struct DriverContext {
    /// A handle to the webdriver.
    driver: Arc<Mutex<WebDriver>>,
    /// Address for the web server.
    server_addr: SocketAddr,
    /// The initial blank window of the webdriver.
    primary_window: WindowHandle,
}

/// Global state shared between all UI tests.
static GLOBAL_STATE: OnceCell<Mutex<Option<GlobalState>>> = OnceCell::const_new();

/// Initialize and get the [`GLOBAL_STATE`].
async fn global_state(tests: Arc<Vec<Test>>, tmp_dir: PathBuf) -> GlobalState {
    let mutex = GLOBAL_STATE
        .get_or_init(|| async {
            let state = async {
                generate_docs(&tests, &tmp_dir).await?;

                let server_addr = start_web_server(&tmp_dir).await?;
                let driver = setup_webdriver().await?;

                let driver_arc = Arc::new(Mutex::new(driver));
                let primary_window = driver_arc.lock().await.window().await.unwrap();

                Ok::<_, anyhow::Error>(Arc::new(DriverContext {
                    driver: driver_arc.clone(),
                    server_addr,
                    primary_window,
                }))
            }
            .await;

            let result = match state {
                Ok(ctx) => GlobalState::Ready(ctx),
                Err(e) => GlobalState::Failed(Arc::new(e)),
            };

            Mutex::new(Some(result))
        })
        .await;

    let guard = mutex.lock().await;
    guard.as_ref().expect("taken").clone()
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let runtime = Runtime::new()
        .map(Arc::new)
        .expect("failed to create Tokio runtime");

    let args = libtest_mimic::Arguments::from_args();
    if !should_run_headless() && !args.list {
        let warning = r#"+------------------------------------+
|                                    |
|                                    |
|  !!! PHOTOSENSITIVITY WARNING !!!  |
|                                    |
|  The UI test suite contains rapid  |
|  window transitions and flashing   |
|  content.                          |
|                                    |
|                                    |
+------------------------------------+"#;
        println!("{}\n", warning.red());

        // The runtime must be entered to allow construction of `Sleep`.
        let _guard = runtime.enter();
        for i in (1..6).rev() {
            println!("The tests will start in {i} seconds.");
            runtime.block_on(async {
                tokio::time::sleep(Duration::from_secs(1)).await;
            });
        }
    }

    let tmp = match TempDir::with_prefix("wdl-doc-ui") {
        Ok(tmp) => tmp,
        Err(e) => {
            eprintln!("failed to create tempdir: {e}");
            return ExitCode::FAILURE;
        }
    };

    let tests = match find_tests() {
        Ok(tests) => Arc::new(tests),
        Err(e) => {
            eprintln!("failed to find tests: {e}");
            return ExitCode::FAILURE;
        }
    };

    let trials = create_trials(tmp.path().to_path_buf(), tests, runtime.clone());
    let conclusion = libtest_mimic::run(&args, trials);

    runtime.block_on(cleanup_global_state());
    conclusion.exit_code()
}

/// Create [`Trial`] instances for all tests.
fn create_trials(tmp: PathBuf, tests: Arc<Vec<Test>>, runtime: Arc<Runtime>) -> Vec<Trial> {
    let mut trials = Vec::new();

    for test in &*tests {
        let test = test.clone();
        let tests = tests.clone();
        let tmp = tmp.clone();
        let runtime = runtime.clone();

        trials.push(Trial::test(
            format!("{}::{}", test.category, test.name),
            move || {
                let task = async move {
                    let ctx = match global_state(tests, tmp.clone()).await {
                        GlobalState::Ready(ctx) => ctx,
                        GlobalState::Failed(e) => {
                            return Err(anyhow!("failed to get global state: {e:#}").into());
                        }
                    };

                    let test_id = test.id();
                    let test_url = format!("http://{}/{test_id}/docs/", ctx.server_addr);
                    let docs_dir = tmp.join(&test_id).join("docs");

                    let mut driver = ctx.driver.lock().await;
                    let tab = driver.new_tab().await?;

                    let test_result = async {
                        driver.switch_to_window(tab.clone()).await?;
                        driver.goto(&test_url).await?;
                        test.test_impl.run(&mut driver, &docs_dir).await?;
                        Ok(())
                    }
                    .await;

                    if let Err(e) = driver.close_window().await {
                        tracing::warn!("Failed to close tab: {e}");
                    }
                    if let Err(e) = driver.switch_to_window(ctx.primary_window.clone()).await {
                        tracing::warn!("Failed to switch to primary window: {e}");
                    }

                    test_result.map_err(|e: anyhow::Error| e.into())
                };

                runtime.block_on(task)
            },
        ));
    }

    trials
}

/// Cleanup the processes related to [`GLOBAL_STATE`].
async fn cleanup_global_state() {
    let Some(global_state) = GLOBAL_STATE.get() else {
        return;
    };

    let mut guard = global_state.lock().await;
    if let Some(state) = guard.take()
        && let GlobalState::Ready(ctx) = state
    {
        let ctx = Arc::try_unwrap(ctx).expect("should be exclusive");
        let driver_mutex = Arc::try_unwrap(ctx.driver).expect("should be exclusive");
        let driver = driver_mutex.into_inner();

        if let Err(e) = driver.quit().await {
            tracing::error!("Failed to quit webdriver: {e}");
        }
    }
}
