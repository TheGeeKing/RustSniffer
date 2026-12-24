# Changelog

## [1.2.0](https://github.com/TheGeeKing/RustSniffer/compare/v1.1.0...v1.2.0) (2026-12-24)


### Features

* **scan:** read the NTFS file table as administrator ([#5](https://github.com/TheGeeKing/RustSniffer/issues/5)) ([6f760ac](https://github.com/TheGeeKing/RustSniffer/commit/6f760acf063fed6668561107e64247067341cbb1))

## [1.1.0](https://github.com/TheGeeKing/RustSniffer/compare/v1.0.0...v1.1.0) (2026-12-24)


### Features

* update the program automatically ([#3](https://github.com/TheGeeKing/RustSniffer/issues/3)) ([c7c2811](https://github.com/TheGeeKing/RustSniffer/commit/c7c28112079ea1be56516617b43ac4117ea08b6b))

## 1.0.0 (2026-12-23)


### Features

* add filters, settings, report templates and snapshots ([3c45e13](https://github.com/TheGeeKing/RustSniffer/commit/3c45e132bc9d9d4d8136a4fbaedb15c92058ca60))
* **map:** keep free space in the bottom right corner ([88304fa](https://github.com/TheGeeKing/RustSniffer/commit/88304fa179f7781d35e93733c716a89cfcfb8e40))
* put the icon in the program file ([6bc5fe1](https://github.com/TheGeeKing/RustSniffer/commit/6bc5fe12264e3ff003b352f5612142a12de36233))
* run on Linux and macOS ([347bd19](https://github.com/TheGeeKing/RustSniffer/commit/347bd19b6591c4fbfb61119e43e521ef81bd0023))
* **scan:** add parallel directory scanner ([9b5f09d](https://github.com/TheGeeKing/RustSniffer/commit/9b5f09d0fd5adedf7793ebffa978dcb82de5cb15))
* **scan:** notify the interface about changes ([6ad7137](https://github.com/TheGeeKing/RustSniffer/commit/6ad713738f01a38cb5e75ae9b1653938e78a7701))
* **scan:** read closed folders as administrator without a new scan ([97fa2dd](https://github.com/TheGeeKing/RustSniffer/commit/97fa2dd455b0522a674831465fe5c3d254ed521f))
* **scan:** support live updates, partial rescans, tags and streams ([057c05a](https://github.com/TheGeeKing/RustSniffer/commit/057c05af76b16ae5fb6eb1e92442ec2a7d3562ca))
* **treemap:** add squarified layout ([6b5b41e](https://github.com/TheGeeKing/RustSniffer/commit/6b5b41e45943f0cc4288b68a34fdd3fc97523842))
* **ui:** add a tree view with a map of all files ([ced9577](https://github.com/TheGeeKing/RustSniffer/commit/ced9577b76483ef08273fba40e93e49d0a4399a5))
* **ui:** add nested block view with zoom and live scan progress ([9898977](https://github.com/TheGeeKing/RustSniffer/commit/9898977215a904e6a908a57a4026f72d1ec82199))
* **ui:** give the toolbar drawn icons with optional labels ([2413c51](https://github.com/TheGeeKing/RustSniffer/commit/2413c51a6112378b1b6043be0a923ff995358d47))
* **ui:** move files to the trash on Linux and macOS ([5d882d6](https://github.com/TheGeeKing/RustSniffer/commit/5d882d6e8bdbd306b43f6584fcf463de2c8fd20b))
* **ui:** rebuild the interface on the new engine ([bc9cb01](https://github.com/TheGeeKing/RustSniffer/commit/bc9cb01bb08f479822704b9bf51e396bbcd9b4e9))
* **ui:** redesign the tabs and let views have their own window ([e7f47a7](https://github.com/TheGeeKing/RustSniffer/commit/e7f47a75d48060680a6dc63b922cb240e1b66c93))
* **ui:** zoom out by double-clicking the outer box ([d66175d](https://github.com/TheGeeKing/RustSniffer/commit/d66175de18965869cfcce34a0eb5dd1d0a513647))


### Bug Fixes

* **map:** stop the tooltip from staying narrow ([603d826](https://github.com/TheGeeKing/RustSniffer/commit/603d826b8a3ca77a615aa1717e3329da85da29d4))
* **scan:** keep live updates alive after the starting thread ends ([2ce742a](https://github.com/TheGeeKing/RustSniffer/commit/2ce742a43d99caae358b4fb2b0984307354a93c1))
* **ui:** close when asked, even after losing the graphics card ([215172a](https://github.com/TheGeeKing/RustSniffer/commit/215172a5307d21b6e9ca26409a8fac9df5b0e529))
* **ui:** survive losing the graphics card ([70f7b08](https://github.com/TheGeeKing/RustSniffer/commit/70f7b08ea822861a0c067926f9fa52f7dc5d110e))


### Performance Improvements

* **filter:** share one empty total between files left out ([18528d7](https://github.com/TheGeeKing/RustSniffer/commit/18528d762a3ac2a466335c39f53dffa55c4616e6))
* **scan:** keep seen files in a table instead of a set ([9642ba1](https://github.com/TheGeeKing/RustSniffer/commit/9642ba17ad8451386b696b4cc1d8996a8cefe450))
* **tree:** store files in less memory ([c74dfb2](https://github.com/TheGeeKing/RustSniffer/commit/c74dfb2c793906df9c8937d8000757db82515b4e))
* **ui:** redraw less often for changes on the disk ([a81c799](https://github.com/TheGeeKing/RustSniffer/commit/a81c799d27cc1a6d4a56807e2f3aba362ac0074b))
* **ui:** start one graphics library instead of three ([95234ba](https://github.com/TheGeeKing/RustSniffer/commit/95234ba505bd247a70d6bd5d684f018955114197))


### Miscellaneous Chores

* start at version 1.0.0 ([c797ada](https://github.com/TheGeeKing/RustSniffer/commit/c797ada8639a4cefa099f8d4dec5ef2cd8232cdf))
