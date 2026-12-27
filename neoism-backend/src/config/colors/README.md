# Colors

## Conversion Enums

```rust
pub enum Format {
    SRGB0_255,
    SRGB0_1,
}
```

Enums are based on color conversion rules:

```bash
Hex #FFFFFF

sRGB   0-255 =  255.000  255.000  255.000
sRGB   0-1.0 =  1.00000  1.00000  1.00000
RGB Adobe 98 =  255.000  255.000  255.000
```

## Conversion to normalized RGBA

```rust
let color: ColorArray =
    ColorBuilder::from_hex(String::from("#151515"), Format::SRGB0_1)
        .unwrap()
        .to_arr();

assert_eq!(color, [21.0 / 255.0, 21.0 / 255.0, 21.0 / 255.0, 1.0]);
```
