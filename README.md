# what-grew

"Your disk is almost full." But last week there was plenty of room! What happened?

**what-grew tells you which folder ate the space, and what you can safely remove.** It's a small program for Windows, free, and nothing leaves your computer.

![The program in the browser](docs/screenshot.png)

## Get it

1. Download `whatgrew.exe` from the [Releases page](https://github.com/ralegionc/what-grew/releases).
2. Double-click it. A page opens in your browser.
3. Windows may warn you because it doesn't know me. If you trust the program, click **More info** and then **Run anyway**. If you'd rather not, all the code is here and you can build it yourself.

## What it does

**It shows what grew.** It writes down how large each folder is. The next time, it compares. You don't get a list of a thousand folders, only the few that explain the difference.

**It finds what can go.** It knows 41 programs and where they leave their rubbish. Every item has a label:

- **Green:** safe to remove.
- **Yellow:** comes back when needed. The program will just have to download it again.
- **Blue:** for your information only.

**One drive at a time, if you like.** With more than one drive, a switch at the top shows **All drives**, only **C:** or only **D:**. At first it looks at your user folder. If another drive isn't measured yet, one click on **Check drive D: too** adds it.

**You can undo it.** Nothing is deleted at once. It goes into an Undo box and stays there for 7 days. One click brings it back.

It never touches documents, photos, passwords or anything it doesn't recognise.

## How it works inside

**Finding the culprit.** If a file grows, its folder grows, and the folder above it, and so on up to the drive. All of them got bigger, but only one is interesting. So the program goes down the tree as long as *one* subfolder explains most of the growth, and stops where it spreads out.

**Why is Undo so fast?** Moving 5 GB should take a while, shouldn't it? Not on the same drive. The data stays where it is, and only the note about where to find it changes.

**The page in your browser.** The program is a small web server that only your own computer can reach. So that no other website can misuse it, it creates a new secret key at every start.

It's written in **Rust**, a language that is fast and prevents many typical memory errors. That's why the whole program is only about 2 MB.

## Try it as a programmer

With Rust installed:

```bash
git clone https://github.com/ralegionc/what-grew
cd what-grew
cargo test
cargo run --release -- grew
cargo run --release -- scan
```

`grew` shows what has become larger, and `scan` what could go. Both only look and change nothing.

## What it can't do

- **It's made for Windows.** On Linux and Mac it can be built, but it knows few folders there.
- **It isn't signed.** A certificate costs money, and that's why Windows warns you.
- **A check takes 7 to 20 seconds.** Reading hundreds of thousands of small files takes time.

## Finding your way around the code

| File | What it does |
|---|---|
| `src/size.rs` | Measures folders |
| `src/diff.rs` | Finds the culprit |
| `src/rules.rs` | Knows the 41 programs |
| `src/quarantine.rs` | The Undo box |
| `src/web.rs` | The page in the browser |

Start with `rules.rs`. Adding a program you know is a good first change.

## Want the details?

The [technical write-up](docs/TECHNICAL.md) has all commands, the weekly note and the security of the web page.
