# allmedia-media-parity

One list of media jobs, run through every backend of
[`allmedia-media`](../allmedia-media). Each output is held against what its
inputs say it should be, and where two backends take the same job, the two
outputs are held against each other, sample by sample. Tests and their helpers
only: nothing depends on this crate, and it is not published.

```sh
cargo test -p allmedia-media-parity -- --nocapture
```

prints which backend does what. This is the table as it is today:

```text
job                                                          cutlass  ffmpeg  compared
merge H.264 + AAC into MP4                                   pass     pass    same
merge fragmented H.264 + AAC, in French, into MP4            pass     pass    same
merge CMAF H.264 + AAC into MP4                              pass     known   known
merge HEVC + AAC into MP4                                    pass     pass    same
merge HEVC named hev1 + AAC into MP4                         pass     pass    same
merge AV1 + AAC into MP4                                     pass     pass    same
merge H.264 + AAC that start late and apart into MP4         pass     known   known
join HLS pieces (fMP4) into MP4                              pass     pass    same
join HLS pieces (fMP4) from the middle into MP4              pass     pass    same
join HLS pieces (fMP4) with one missing into MP4             pass     pass    same
join HLS pieces (fMP4) whose clock starts again into MP4     pass     known   known
join DASH pieces (picture) into MP4                          pass     pass    same
join DASH pieces (sound) into M4A                            pass     pass    same
remux fragmented MP4 into MP4                                pass     pass    same
remux MP4 into MP4                                           pass     pass    same
remux MP4 whose pixels are not square into MP4               pass     pass    same
remux MP4 whose pixels are a little wide into MP4            pass     pass    same
remux MP4 whose picture is turned into MP4                   pass     pass    same
remux MP4 whose picture is mirrored into MP4                 pass     pass    same
remux MP4 whose picture is mirrored and turned into MP4      pass     pass    same
remux MP4 with a title into MP4                              pass     pass    same
merge H.264 with a title + AAC into MP4                      pass     pass    same
join HLS pieces (fMP4) with a title into MP4                 pass     pass    same
extract AAC from MP4 with a title into M4A                   pass     pass    same
remux fragmented M4A into M4A                                pass     pass    same
extract AAC from MP4 into M4A                                pass     pass    same
extract AAC from fragmented MP4 into M4A                     pass     pass    same
extract AAC from MP4 into raw AAC                            pass     pass    same
convert AAC from MP4 into MP3                                pass     pass    same
convert AAC from MP4 with a title into MP3                   pass     pass    same
extract Opus from WebM into Ogg                              pass     pass    same
extract Opus from WebM with a title into Ogg                 pass     pass    same
extract Opus in 5.1 from WebM into Ogg                       pass     pass    same
merge H.264 + Opus into MP4                                  pass     pass    same
merge H.264 + Opus in 5.1 into MP4                           pass     pass    same
merge H.264 + Opus from Ogg, with a title, into MP4          pass     known   known
remux Ogg with a title into WebM                             pass     pass    same
remux Ogg with a title into MP4                              pass     pass    same
merge VP9 + Opus into WebM                                   pass     pass    same
merge VP9 + Opus into MKV                                    pass     pass    same
merge AV1 + Opus into WebM                                   pass     pass    same
join HLS pieces (MPEG-TS) into MP4                           pass     pass    same
join HLS pieces (MPEG-TS), the sound alone, into M4A         pass     pass    same
write tags and a cover into MP4                              pass     pass    same
write tags and a PNG into an MP4 that starts with its index  pass     pass    same
write tags and a cover into an MP4 with a title              pass     pass    same
write tags and a cover into M4A                              pass     pass    same
write tags and a cover into MP3                              pass     pass    same
merge H.264 + AAC + WebVTT into MP4                          -        pass    -
merge VP9 + Opus + SRT into MKV                              -        pass    -
merge VP8 + Vorbis into WebM                                 pass     pass    same
merge AV1 from WebM + Opus into WebM                         pass     pass    same
merge VP9 in HDR that is turned + Opus into WebM             pass     pass    same
merge H.264 + Opus into MKV                                  pass     pass    same
merge HEVC + Opus, in French, into MKV                       pass     known   known
merge VP9 + AAC into MKV                                     pass     known   known
remux WebM into MKV                                          pass     pass    same
remux VP9 in HDR10 into MKV                                  pass     pass    same
remux VP9 that is see-through into MKV                       pass     pass    same
remux MKV into WebM                                          pass     pass    same
remux MKV with H.264 + AAC into MKV                          pass     pass    same
remux MP4 into MKV                                           pass     known   known
remux MP4 whose picture is turned into MKV                   pass     known   known
remux MP4 whose picture is mirrored and turned into MKV      pass     known   known
remux MP4 whose pixels are not square into MKV               pass     known   known
extract Opus from WebM into WebM                             pass     pass    same
extract AAC from MKV into MKV                                pass     pass    same
join WebM pieces (picture) into WebM                         pass     pass    same
join WebM pieces (picture) with one missing into WebM        pass     pass    same
join WebM pieces (sound) into WebM                           pass     pass    same
join WebM pieces whose clock starts again into WebM          pass     known   known
```

- `pass`: the output is what its inputs say it should be.
- `known`: it is not, or there is no output, in a way that is written down with
  the job. The reason is printed under the table.
- `-`: the backend says that it does not do this. Its reason is printed too.
- `same`: the outputs of the two backends agree.

`FAIL` and `DIFFER` do not belong in it: they fail the test. When a change
moves a job from one column to another, the test says that this table is out of
date, and passes.

## What is compared

`ffprobe` reads every file, so that neither backend judges itself:

- the number of tracks, their order, codecs and languages, and the four letters
  an MP4 has for each codec
- what the decoder is told before the first sample, by its hash
- the size of the picture, the whole matrix that turns or mirrors it, the shape
  of its pixels, its colours, the rate and the channels of the sound
- the number of samples, the MD5 of each, and which of them playing can begin
  at
- when each sample is shown, and which are decoded and not shown
- the distance between picture and sound
- where the file begins: within two frames of zero, wherever its inputs begin
- how long the file plays, within one frame
- what each subtitle says, when it is shown and for how long
- tags and the cover

Times may be 2 ms apart, because an edit list counts in thousandths of a second
and each writer rounds in its own way. Sound that was encoded again is compared
by codec and length alone, and by how it sounds in a test of its own, see
[Sound](#sound).

Samples that come out of MPEG-TS or raw AAC may be wrapped in two ways, and the
decoder settings repeated in them may be left in or taken out. What is compared
there is the media inside.

`ffprobe` comes from the same project as ffmpeg, so a mistake the two share
does not show. One is known, and the job "merge CMAF H.264" goes around it.

## Sound

`src/audio.rs`, `tests/audio.rs` and `tests/start.rs` hold sound against sound,
with ffmpeg as the decoder but where something else is said. A file on which it gives a warning fails.

- **Raw AAC** has the frames of its input, by size and MD5, from an MP4, a
  fragmented MP4, an MPEG-TS and a raw file.
- **MP3** is decoded and held against the decoded AAC it was made of, mono and
  stereo at 44.1 and 48 kHz, with the bitrate left open and with 192 kbit/s. It
  is as long within one frame (1152 samples), and not one sample earlier or
  later. The error lies at least 25 dB below the sound with tones and a little
  noise, and 5 dB with noise alone; and nowhere is it more than 3 dB worse than
  what ffmpeg's encoder does with the same. Seen with ffmpeg 8.1.1: 33 to 39 dB
  (ffmpeg 29 to 34), and 6 to 12 dB with noise (ffmpeg 4 to 12).
- **A copied M4A** of Apple's encoder or of ffmpeg's has as many samples to play
  as before, by ffmpeg and by `afinfo`, and so does a copy of the copy, M4A or
  MP4. On a Mac only.
- **A copied click** (`tests/start.rs`) is where its input has it, within 32
  samples of a frame of 1024: for ffmpeg, for Apple's decoder (`afconvert`) and for
  Apple's player (`avconvert`). That goes for sound with an edit, with Apple's note,
  in fragments that say nothing and out of MPEG-TS, alone and beside a picture with
  a flash, whose place is looked at too. The files are fixtures, so it needs no
  ffmpeg. Without Apple's tools the boxes that speak to them are still looked at.
- **What Cutlass refuses on looking at the file** (5.1 for MP3, AAC Main,
  HE-AAC) leaves no file and is then done by ffmpeg. HE-AAC is made with Apple's
  encoder and left out where there is none.

## What may differ

These change nothing for a player. Whether they were seen between an output and
its inputs or between two outputs, they are printed under the table with the
reason and the first job they were seen in, never passed over in silence:

- the order of the boxes in an MP4, and free space between them
- how picture and sound take turns in the file
- the unit that times are counted in
- where the whole file starts, when all tracks move together and by no more than
  two frames; an input may start anywhere
- the last thousandth of a second of an edit list
- the label of a track
- decoder settings repeated inside the samples

## What is known to be wrong

A job can carry a mark that says which backend gets it wrong, in what, and why.
What it names is something about the output, or words of the error when the
backend says that it does the job and then fails in it. The mark covers what it
names and nothing else, and it fails the test on the day the backend gets it
right, so it cannot outlive its reason. The marks are in
[`src/jobs.rs`](src/jobs.rs) and [`src/webm.rs`](src/webm.rs).

A mark on ffmpeg is about the release it was seen in, 8.1.1, and not about code
of this repository. When another release gets it right, that is printed under
the table and the test passes.

| Job | Wrong in | What happens |
| --- | --- | --- |
| merge a picture in CMAF fragments | ffmpeg | The picture comes a frame or more late. |
| merge a picture with sound that has a title | ffmpeg | The title is lost: only the first input is asked. |
| merge tracks that start late and apart | ffmpeg | The first packet of sound, some 20 ms, is not heard. |
| join fMP4 or WebM pieces whose clock starts again | ffmpeg | All that follows is squeezed into an instant. |
| put HEVC into MKV | ffmpeg | The mark is taken off that says the parameter sets in the header are all there are. The sets are the same. |
| put AAC from an MP4 into MKV | ffmpeg | The silence that the encoder began with, 23 ms, is heard, and the picture waits for it. |

## Without ffmpeg

The suite passes on a machine that has no ffmpeg. Its column is left out, and
so are the jobs whose files ffmpeg makes. The rest runs through Cutlass, held
to the contract that every backend has to keep, but with no `ffprobe` no output
is read. All of this is printed under "not done".

To see that on a machine that has one:

```sh
ALLMEDIA_PARITY_WITHOUT_FFMPEG=1 cargo test -p allmedia-media-parity -- --nocapture
```

## The files

The jobs start from the fixtures of `allmedia-media-cutlass`, and from files
that ffmpeg makes from them or from its own test pictures and tones. All of it
is made under `target/tmp` and removed when the test is over. A test that fails
leaves its files there and says where; the next run clears them.

To add a job, add it to the list in [`src/jobs.rs`](src/jobs.rs), or to the one
in [`src/webm.rs`](src/webm.rs) when it is about WebM or Matroska. A file that
has to be made for it gets its recipe in [`src/sources.rs`](src/sources.rs).

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
