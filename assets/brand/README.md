# Brand assets

![Sonafolio wordmark and color palette](identity.svg)

The mark folds a strip of paper into an S. Use the square mark for app icons and the horizontal wordmark on light backgrounds. Leave clear space at least one quarter of the mark’s height around the artwork. Use the reverse wordmark on ink backgrounds. Both wordmarks contain outlined glyphs and do not need installed fonts.

| Artwork | Scalable original | Transparent PNG for documents and slides |
| --- | --- | --- |
| App mark | [SVG](mark.svg) | [1024 × 1024 PNG](mark-1024.png) |
| Wordmark on light backgrounds | [SVG](wordmark.svg) | [PNG](wordmark.png) |
| Wordmark on dark backgrounds | [SVG](wordmark-reverse.svg) | [PNG](wordmark-reverse.png) |

| Color | Hex | Role |
| --- | --- | --- |
| Ink | `#202D45` | Brand mark, navigation and primary text |
| Paper | `#F8F6F1` | Light workspace canvas |
| Ivory | `#FFF7E9` | Reverse mark and selected navigation text |
| Apricot | `#F5A27F` | Fold in the mark and actions on ink |
| Terracotta | `#9C432E` | Primary actions on light surfaces |
| Slate | `#546273` | Secondary text |

Instrument Serif sets meeting titles and the wordmark. Instrument Sans is used for the interface, transcript and editable text. Both fonts are bundled under the SIL Open Font License. Dark mode uses deep slate surfaces, light text and apricot primary actions. Capture states include a text label as well as color.

### Desktop text

GPUI registers regular Instrument Sans and separate medium, semibold and bold faces so native font matching can select each weight. The static files use the same SIL Open Font License as the variable original. Regenerate each from this directory with fonttools varLib.instancer InstrumentSans.ttf wdth=100 wght=600 --update-name-table -o InstrumentSans-600.ttf, substituting 500, 600 or 700 in both places.
