Output assets/demo.gif
Require bash
Require cargo
Require rustc
Set Shell "bash"
Set Width 1180
Set Height 570
Set FontSize 18
Set TypingSpeed 30ms

Hide
Type `root=$PWD; demo=$(mktemp -d); trap 'rm -rf -- "$demo"' EXIT; cargo build --locked && rustc --edition=2024 tests/fixtures/fake_ytdlp.rs -o "$demo/yt-dlp-demo" && mkdir "$demo/captions" && cp tests/fixtures/rolling.vtt "$demo/captions/Demo playlist [demo].en.vtt" && cd "$demo" && export PATH="$root/target/debug:$PATH" && clear && printf 'Demo ready %s\n' offline`
Enter
Wait+Screen@5m /Demo ready offline/
Show

Type "ytsled sync https://example.test/demo --yt-dlp ./yt-dlp-demo --max-videos 1"
Enter
Wait+Screen /finished sync/
Sleep 1s
Type "ytsled clean-subs captions --output dataset --format jsonl --chunk-words 6 --chunk-overlap 2"
Enter
Wait+Screen /exported transcripts/
Sleep 1s
Type "head -n 2 dataset/transcripts.jsonl"
Enter
Sleep 4s

Hide
Type "exit"
Enter
