# allmedia-torrent

BitTorrent, written from scratch. This crate starts with the data formats and
does no I/O: it reads and writes bytes you hand it.

- **`bencode`**: the encoding every BitTorrent structure uses.
- **`metainfo`**: `.torrent` files.
- **`magnet`**: magnet links.
