use std::{
    borrow::Cow,
    ffi::OsStr,
    fmt::Write as _,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{bail, ensure, Context};
use mdbook_preprocessor::{book::SectionNumber, PreprocessorContext};
use pulldown_cmark::{CowStr, Event, LinkType, Tag, TagEnd};

use crate::config::{Config, Fonts};

/// Represents the backend for processing D2 diagrams
pub struct Backend {
    /// Absolute path to the D2 binary
    path: PathBuf,
    /// Relative path to the output directory for generated diagrams
    output_dir: PathBuf,
    /// Absolute path to the source directory of the book
    source_dir: PathBuf,
    /// Layout engine to use for D2 diagrams
    layout: Option<String>,
    inline: bool,
    /// Whether a diagram that fails to render should fail the whole build
    fail_on_error: bool,
    fonts: Option<Fonts>,
    theme_id: Option<String>,
    dark_theme_id: Option<String>,
    /// D2 source prepended to every diagram
    prelude: Option<Prelude>,
}

/// D2 source prepended to every diagram
struct Prelude {
    /// Path to the prelude file, as configured
    path: PathBuf,
    /// Contents of the prelude file, always ending with a newline
    source: String,
    /// Number of lines in `source`
    lines: usize,
}

impl Prelude {
    /// Reads the prelude file
    ///
    /// # Arguments
    /// * `path` - Path to the prelude file, relative to `root`
    /// * `root` - Absolute path to the root directory of the book
    fn load(path: PathBuf, root: &Path) -> anyhow::Result<Self> {
        let mut source = fs::read_to_string(root.join(&path))
            .with_context(|| format!("failed to read D2 prelude '{}'", path.display()))?;
        // the diagram must start on a line of its own
        if !source.ends_with('\n') {
            source.push('\n');
        }
        let lines = source.matches('\n').count();

        Ok(Self {
            path,
            source,
            lines,
        })
    }

    /// Rewrites `-:LINE:` locations in D2 output, which count the lines of the
    /// prelude and the diagram together, to point into one of them
    ///
    /// Locations in the diagram keep the `-` (stdin) prefix, locations in the
    /// prelude are prefixed with its path instead.
    fn remap_locations(&self, output: &str) -> String {
        let mut remapped = String::with_capacity(output.len());
        let mut rest = output;

        while let Some(index) = rest.find("-:") {
            remapped.push_str(&rest[..index]);
            let after = &rest[index + 2..];
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();

            match after[..digits].parse::<usize>() {
                Ok(line) if after[digits..].starts_with(':') => {
                    if line > self.lines {
                        write!(remapped, "-:{}", line - self.lines)
                    } else {
                        write!(remapped, "{}:{line}", self.path.display())
                    }
                    .expect("writing to a String can't fail");
                    rest = &after[digits..];
                }
                // not a location, e.g. `failed to compile -: ...`
                _ => {
                    remapped.push_str("-:");
                    rest = after;
                }
            }
        }
        remapped.push_str(rest);

        remapped
    }
}

/// Context for rendering a specific diagram
#[derive(Debug, Clone, Copy)]
pub struct RenderContext<'a> {
    /// Relative path to the current chapter file
    path: &'a Path,
    /// Name of the current chapter
    chapter: &'a str,
    /// Section number of the current chapter
    section: Option<&'a SectionNumber>,
    /// Index of the current diagram within the chapter
    diagram_index: usize,
}

impl<'a> RenderContext<'a> {
    /// Creates a new [`RenderContext`]
    pub const fn new(
        path: &'a Path,
        chapter: &'a str,
        section: Option<&'a SectionNumber>,
        diagram_index: usize,
    ) -> Self {
        Self {
            path,
            chapter,
            section,
            diagram_index,
        }
    }
}

/// Generates a filename for a diagram based on its context
///
/// Returns a relative path for the diagram file
fn filename(ctx: &RenderContext) -> String {
    format!(
        "{}{}.svg",
        ctx.section.cloned().unwrap_or_default(),
        ctx.diagram_index
    )
}

impl Backend {
    /// Creates a new Backend instance
    ///
    /// # Arguments
    /// * `config` - Configuration for the D2 preprocessor
    /// * `root` - Absolute path to the book's root directory
    /// * `source_dir` - Absolute path to the book's source directory
    ///
    /// # Errors
    ///
    /// Returns an error if the configured prelude can't be read.
    pub fn new(config: Config, root: &Path, source_dir: PathBuf) -> anyhow::Result<Self> {
        let prelude = config
            .prelude
            .map(|path| Prelude::load(path, root))
            .transpose()?;

        Ok(Self {
            path: config.path,
            output_dir: config.output_dir,
            layout: config.layout,
            inline: config.inline,
            fail_on_error: config.fail_on_error,
            source_dir,
            fonts: config.fonts,
            theme_id: config.theme_id,
            dark_theme_id: config.dark_theme_id,
            prelude,
        })
    }

    /// Creates a Backend instance from a [`PreprocessorContext`]
    ///
    /// # Arguments
    /// * `ctx` - The preprocessor context
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration is invalid or the configured
    /// prelude can't be read.
    pub fn from_context(ctx: &PreprocessorContext) -> anyhow::Result<Self> {
        let config: Config = ctx
            .config
            .get("preprocessor.d2")
            .context("Unable to deserialize d2 preprocessor config")?
            .context("d2 preprocessor config not found")?;
        let source_dir = ctx.root.join(&ctx.config.book.src);

        Self::new(config, &ctx.root, source_dir)
    }

    /// Whether a diagram that fails to render should fail the whole build
    pub const fn fail_on_error(&self) -> bool {
        self.fail_on_error
    }

    /// Constructs the absolute file path for a diagram
    ///
    /// # Arguments
    /// * `ctx` - The render context for the diagram
    fn filepath(&self, ctx: &RenderContext) -> PathBuf {
        let filepath = Path::new(&self.source_dir).join(self.relative_file_path(ctx));
        filepath
    }

    /// Constructs the relative file path for a diagram
    ///
    /// # Arguments
    /// * `ctx` - The render context for the diagram
    fn relative_file_path(&self, ctx: &RenderContext) -> PathBuf {
        let filename = filename(ctx);
        self.output_dir.join(filename)
    }

    /// Renders a D2 diagram and returns the appropriate markdown events
    ///
    /// # Arguments
    /// * `ctx` - The render context for the diagram
    /// * `content` - The D2 diagram content
    pub fn render(
        &self,
        ctx: &RenderContext,
        content: &str,
    ) -> anyhow::Result<Vec<Event<'static>>> {
        let mut args = self.basic_args();
        if self.inline {
            // an XML declaration is not valid inside an HTML page
            args.insert(0, OsStr::new("--no-xml-tag"));
        }
        let diagram = self.run_process(ctx, content, args)?;

        // an empty diagram is compiled successfully, but produces no output
        ensure!(
            !diagram.is_empty(),
            "D2 diagram ({}, #{}) is empty",
            ctx.chapter,
            ctx.diagram_index
        );

        if self.inline {
            Ok(vec![Event::Html(
                format!("\n<pre>{diagram}</pre>\n").into(),
            )])
        } else {
            self.render_embedded(ctx, &diagram)
        }
    }

    fn render_embedded(
        &self,
        ctx: &RenderContext,
        diagram: &str,
    ) -> anyhow::Result<Vec<Event<'static>>> {
        let filepath = self.filepath(ctx);
        fs::create_dir_all(filepath.parent().expect("diagram path has a parent"))?;
        fs::write(&filepath, diagram)?;

        let depth = ctx.path.ancestors().count() - 2;
        let rel_path: PathBuf = std::iter::repeat_n(Path::new(".."), depth)
            .collect::<PathBuf>()
            .join(self.relative_file_path(ctx));

        Ok(vec![
            Event::Start(Tag::Paragraph),
            Event::Start(Tag::Image {
                link_type: LinkType::Inline,
                dest_url: rel_path
                    .to_string_lossy()
                    .to_string()
                    .replace('\\', "/")
                    .into(),
                title: CowStr::Borrowed(""),
                id: CowStr::Borrowed(""),
            }),
            Event::End(TagEnd::Image),
            Event::End(TagEnd::Paragraph),
        ])
    }

    fn basic_args(&self) -> Vec<&OsStr> {
        let mut args = vec![];

        if let Some(fonts) = &self.fonts {
            args.extend([
                OsStr::new("--font-regular"),
                fonts.regular.as_os_str(),
                OsStr::new("--font-italic"),
                fonts.italic.as_os_str(),
                OsStr::new("--font-bold"),
                fonts.bold.as_os_str(),
            ]);
        }
        if let Some(layout) = &self.layout {
            args.extend([OsStr::new("--layout"), layout.as_ref()]);
        }
        if let Some(theme_id) = &self.theme_id {
            args.extend([OsStr::new("--theme"), theme_id.as_ref()]);
        }
        if let Some(dark_theme_id) = &self.dark_theme_id {
            args.extend([OsStr::new("--dark-theme"), dark_theme_id.as_ref()]);
        }
        args.push(OsStr::new("-"));
        args
    }

    /// Runs the D2 process to generate a diagram
    ///
    /// # Arguments
    /// * `ctx` - The render context for the diagram
    /// * `content` - The D2 diagram content
    /// * `args` - Additional arguments for the D2 process
    fn run_process<I, S>(
        &self,
        ctx: &RenderContext,
        content: &str,
        args: I,
    ) -> anyhow::Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let child = Command::new(&self.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .args(args)
            .spawn()
            .with_context(|| {
                format!(
                    "failed to run D2 binary '{}' ({}, #{})",
                    self.path.display(),
                    ctx.chapter,
                    ctx.diagram_index
                )
            })?;

        let write_input = || {
            let mut stdin = child.stdin.as_ref().unwrap();
            if let Some(prelude) = &self.prelude {
                stdin.write_all(prelude.source.as_bytes())?;
            }
            stdin.write_all(content.as_bytes())
        };
        write_input().with_context(|| {
            format!(
                "failed to write D2 diagram to stdin ({}, #{})",
                ctx.chapter, ctx.diagram_index
            )
        })?;

        let output = child.wait_with_output().with_context(|| {
            format!(
                "failed to wait for D2 process ({}, #{})",
                ctx.chapter, ctx.diagram_index
            )
        })?;
        if output.status.success() {
            let diagram = String::from_utf8_lossy(&output.stdout).to_string();
            Ok(diagram)
        } else {
            let mut stderr = String::from_utf8_lossy(&output.stderr);
            if let Some(prelude) = &self.prelude {
                stderr = Cow::Owned(prelude.remap_locations(&stderr));
            }
            let src = format!("\n{stderr}").replace('\n', "\n  ");
            let msg = format!(
                "failed to compile D2 diagram ({}, #{}):{src}",
                ctx.chapter, ctx.diagram_index
            );
            bail!(msg)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use test_case::test_case;

    use super::Prelude;

    fn prelude() -> Prelude {
        Prelude {
            path: PathBuf::from("prelude.d2"),
            source: String::from("vars: {\n  fill: red\n}\n"),
            lines: 3,
        }
    }

    #[test_case(
        "err: failed to compile -: -:4:4: maps must be terminated with }"
        => "err: failed to compile -: -:1:4: maps must be terminated with }"
        ; "diagram"
    )]
    #[test_case(
        "err: failed to compile -: -:1:7: maps must be terminated with }"
        => "err: failed to compile -: prelude.d2:1:7: maps must be terminated with }"
        ; "prelude"
    )]
    #[test_case(
        "err: failed to compile -: -:3:1: a\nerr: -:5:2: b\n"
        => "err: failed to compile -: prelude.d2:3:1: a\nerr: -:2:2: b\n"
        ; "multiple"
    )]
    #[test_case("err: -:x -:12 -: -:" => "err: -:x -:12 -: -:"; "not a location")]
    fn remap_locations(output: &str) -> String {
        prelude().remap_locations(output)
    }
}
