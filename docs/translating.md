# Translate Sonafolio

Sonafolio's desktop interface uses [Fluent](https://projectfluent.org/) files in [crates/desktop/locales](https://github.com/acourtiol/sonafolio/tree/main/crates/desktop/locales). You can propose translations on GitHub without writing Rust or signing up for a translation service.

## Fix a translation

1. Edit the existing `.ftl` file for your language and keep the message ID to the left of `=`.
2. Translate the sentence around any variables, such as `{ $count }`. Keep the variable names intact. In a plural message, keep the selector and the default branch marked with `*`. Use the plural categories your language needs.
3. Preview the change if you can. Open a pull request and mention the screens you checked.

Use the English catalog for the source text and the French catalog for another example. Follow the wording already used for terms such as *notebook*, *recording*, and *transcript*. Keep `Sonafolio`, URLs, shortcuts, and technical codes as written.

## Add a language

1. Create a file named for the language's [BCP 47 tag](https://www.w3.org/International/articles/language-tags/), such as `pt-BR.ftl` or `zh-Hant.ftl`.
2. Set `locale-name` to the language's name as its speakers write it. Copy the message IDs you want to translate from `en.ftl`. Leave entries without a translation out of the draft. The preview uses English for those entries.
3. Open a pull request, even if it covers only part of the interface. A maintainer can add the tag to `published.txt` after the catalog is complete and the interface has been reviewed.

The first languages we'd like help with are Spanish, German, Italian, Brazilian Portuguese, Polish, Turkish, Ukrainian, Hindi, Japanese, Korean, and Simplified and Traditional Chinese. Contributions for other languages are welcome.

## Preview and check

Follow the [development setup](development.md), then run these commands from the repository root. Replace `pt-BR` with the tag you are working on.

```sh
cargo test --locked -p sonafolio-desktop localization::tests
SONAFOLIO_PREVIEW_LOCALE=pt-BR cargo run --locked -p sonafolio-desktop
```

In PowerShell, set `$env:SONAFOLIO_PREVIEW_LOCALE = "pt-BR"` before running the second command. The override works in development builds. Review onboarding, Settings, recording, and transcript review. Check long labels in a narrow window and confirm that keyboard navigation and readable text still work.

The language of the interface is independent of the language you record or choose for summaries.
