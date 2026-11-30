# `speed1-base` vs `speed1-fast`

17 tasks in both runs (speed-up = A time / B time; > 1 means B is faster).

- agent time, total: 672 s -> 616 s, **1.09x**; per task geometric mean 1.11x, median 1.1x
- score: 17 -> 17

| per task, mean | A | B |
|---|---|---|
| model turns | 7.8 | 8.0 |
| model s | 19.8 | 21.5 |
| tool s | 18.9 | 14.1 |
| fixed waits s | 8.1 | 0.0 |
| CLI s | 0.8 | 0.6 |
| after last action s | 4.8 | 3.5 |
| actions | 11.9 | 11.6 |
| screenshots | 3.4 | 6.7 |
| wait calls | 4.5 | 0.0 |

| domain | tasks | A s | B s | speed-up | score A | score B |
|---|---|---|---|---|---|---|
| chrome | 3 | 139 | 99 | 1.40 | 3 | 3 |
| gimp | 1 | 28 | 24 | 1.14 | 1 | 1 |
| libreoffice_calc | 2 | 68 | 71 | 0.96 | 2 | 2 |
| libreoffice_impress | 1 | 31 | 29 | 1.08 | 1 | 1 |
| libreoffice_writer | 1 | 74 | 71 | 1.05 | 1 | 1 |
| multi_apps | 5 | 235 | 240 | 0.98 | 5 | 5 |
| os | 1 | 18 | 20 | 0.88 | 1 | 1 |
| thunderbird | 1 | 19 | 22 | 0.88 | 1 | 1 |
| vlc | 1 | 26 | 18 | 1.45 | 1 | 1 |
| vs_code | 1 | 33 | 21 | 1.60 | 1 | 1 |

| domain | task | A s | B s | speed-up | turns A/B | waits s A/B | score A/B |
|---|---|---|---|---|---|---|---|
| chrome | `030eeff7` | 16.1 | 9.8 | 1.64 | 4/3 | 4.5/0.0 | 1/1 |
| chrome | `3299584d` | 90.5 | 62.3 | 1.45 | 11/11 | 27.5/0.0 | 1/1 |
| chrome | `6766f2b8` | 32.8 | 27.2 | 1.21 | 5/6 | 8.0/0.0 | 1/1 |
| gimp | `06ca5602` | 27.8 | 24.4 | 1.14 | 7/8 | 9.3/0.0 | 1/1 |
| libreoffice_calc | `1954cced` | 35.2 | 40.2 | 0.88 | 9/11 | 8.4/0.0 | 1/1 |
| libreoffice_calc | `4188d3a4` | 32.8 | 30.7 | 1.07 | 8/7 | 5.5/0.0 | 1/1 |
| libreoffice_impress | `15aece23` | 31.3 | 29.1 | 1.08 | 9/10 | 4.0/0.0 | 1/1 |
| libreoffice_writer | `adf5e2c3` | 74.5 | 71.1 | 1.05 | 18/15 | 10.0/0.0 | 1/1 |
| multi_apps | `20236825` | 23.4 | 26.1 | 0.90 | 3/4 | 3.5/0.0 | 1/1 |
| multi_apps | `81c425f5` | 42.5 | 38.8 | 1.10 | 8/11 | 13.0/0.0 | 1/1 |
| multi_apps | `8e116af7` | 51.8 | 75.4 | 0.69 | 10/16 | 7.0/0.0 | 1/1 |
| multi_apps | `aceb0368` | 71.2 | 63.7 | 1.12 | 11/12 | 9.5/0.0 | 1/1 |
| multi_apps | `b5062e3e` | 46.1 | 36.2 | 1.27 | 6/5 | 10.0/0.0 | 1/1 |
| os | `13584542` | 18.0 | 20.5 | 0.88 | 2/3 | 3.5/0.0 | 1/1 |
| thunderbird | `a10b69e1` | 19.0 | 21.6 | 0.88 | 6/5 | 4.3/0.0 | 1/1 |
| vlc | `386dbd0e` | 25.8 | 17.8 | 1.45 | 9/5 | 3.0/0.0 | 1/1 |
| vs_code | `e2b5e914` | 33.0 | 20.6 | 1.60 | 7/4 | 6.0/0.0 | 1/1 |

Not compared: 0 tasks only in A, 3 only in B.
