# صناعة المودات لسيرفرات Vice Link

[English](MODDING.md)

يستطيع سيرفر Vice Link أن يشغّل **مودات**: مجلدات فيها سكربتات بلغة [Luau](https://luau.org) تُسمّى
**موارد** (resources). وهي نفس الموارد التي يشغّلها سيرفر [SixM](https://github.com/traidy2222/sixm).
المورد المصنوع لـ SixM يعمل على Vice Link **بدون أي تغيير**، ما دام يستعمل فقط الأجزاء الموجودة في
Vice Link (الجداول أدناه). دليل SixM نفسه في
[docs/modding](https://github.com/traidy2222/sixm/tree/main/docs/modding)؛ وهذه الصفحة تشرح كيف تعمل
الموارد على Vice Link وما المختلف.

صندوق Luau المعزول والأحداث والمؤقتات والأوامر هي كود SixM نفسه (GPL-3.0-or-later، مستعمل بإذن؛
انظر [NOTICE.md](../NOTICE.md))، لذلك يتصرف السكربت بنفس الطريقة في الاثنين.

## المحتويات

1. [لمن هذا الدليل](#1-لمن-هذا-الدليل)
2. [ماذا تحتاج](#2-ماذا-تحتاج)
3. [بداية سريعة: أول مورد لك](#3-بداية-سريعة-أول-مورد-لك)
4. [المجلد: resource.toml و package.toml](#4-المجلد-resourcetoml-و-packagetoml)
5. [الواجهة البرمجية (API)](#5-الواجهة-البرمجية-api)
6. [المناطق](#6-المناطق)
7. [الأبعاد](#7-الأبعاد)
8. [الوقت والطقس](#8-الوقت-والطقس)
9. [حفظ البيانات: store وقاعدة البيانات](#9-حفظ-البيانات-store-وقاعدة-البيانات)
10. [الأوامر](#10-الأوامر)
11. [الحدود والأمان](#11-الحدود-والأمان)
12. [ما ليس في Vice Link بعد](#12-ما-ليس-في-vice-link-بعد)
13. [اختبار المود](#13-اختبار-المود)
14. [النشر للاعبين](#14-النشر-للاعبين)
15. [حل المشاكل](#15-حل-المشاكل)

## 1. لمن هذا الدليل

- **أصحاب السيرفرات** الذين يريدون إضافة مود صنعه شخص آخر.
- **صنّاع المودات** الذين يريدون كتابة طور لعب أو متجر أو سباق أو أداة لسيرفر.

أنت تكتب ملفات نصية فقط. لا يوجد بناء (compile)، واللاعبون لا يثبّتون شيئاً.

للأطوار الأعمق يملك Vice Link أيضاً سكربتات WebAssembly خاصة به: [SCRIPTING.md](SCRIPTING.md).

## 2. ماذا تحتاج

- **محرر نصوص.** أي محرر يكفي.
- **سيرفر Vice Link مستقل** (`vicelink-server`، النسخة 0.24.0). انظر [HOSTING.ar.md](HOSTING.ar.md).
  الموارد تعمل فقط على السيرفر المستقل: اللعبة التي تستضيفها من قائمة اللعبة لا تشغّل أي مورد.
- **لا تحتاج اللعبة لتبدأ.** السيرفر وحده يفحص سكربتات السيرفر ويشغّلها. تحتاج اللعبة (ولاعباً
  ثانياً) فقط لترى ما تفعله سكربتات اللاعب.

## 3. بداية سريعة: أول مورد لك

1. بجانب `server.ini` أنشئ مجلداً اسمه `resources` (السيرفر لا ينشئه وحده).
2. داخله أنشئ مجلداً للمورد، مثلاً `resources/hello`. الاسم من 1 إلى 48 حرفاً إنجليزياً أو رقماً أو
   `-` أو `_`.
3. اكتب `resources/hello/resource.toml`:

   ```toml
   description = "Says hello"
   version = "1.0"
   server_scripts = ["server.luau"]
   client_scripts = ["client.luau"]
   ```

4. اكتب `resources/hello/server.luau` (يعمل على السيرفر):

   ```lua
   register_command("hello", function(source, args)
       if source == 0 then return print("Hello, console") end
       net.emit(source, "hello:say", "Hello from the server")
   end, { help = "Get a greeting" })
   ```

5. اكتب `resources/hello/client.luau` (يعمل في لعبة كل لاعب):

   ```lua
   net.on("hello:say", function(text)
       ui.notify(text)
   end)
   ```

6. شغّل السيرفر، أو اكتب `start hello` في الـ console. السجل يكتب
   `[res] hello started: ...` أو `[res] hello refused: <السبب>`.
7. غيّرت ملفاً؟ اكتب `restart hello`. لا يحتاج أحد أن يخرج ويدخل: اللاعبون يأخذون السكربتات الجديدة
   فوراً.

في اللعبة اكتب `/hello` في الدردشة: يظهر إشعار "Hello from the server".

ويستطيع السيرفر أن يصنع لك مجلداً جاهزاً للبداية:

```bash
vicelink-server pkg new resources/myshop     # package.toml و server/main.luau و client/main.luau
vicelink-server pkg check resources/myshop   # يقرأه كما سيقرأه السيرفر ويقول ما الخطأ
```

أمثلة أخرى، كلها من SixM نفسه وتعمل بدون تغيير في اختبارات Vice Link:
[`mp-server/examples/resources`](../mp-server/examples/resources): `hello` و`notes` (قاعدة بيانات)
و`lap` و`delivery` و`shop`.

## 4. المجلد: resource.toml و package.toml

في مجلد المورد **واحد** من ملفين. أي مفتاح غير معروف في أي منهما يجعل المورد مرفوضاً.

### resource.toml (ملف SixM)

```toml
description = "Says hello"
version = "1.0"
server_scripts = ["server.luau"]
client_scripts = ["client.luau"]
files = ["data.json"]      # ملفات نصية تقرؤها سكربتات اللاعب بـ files.read
autostart = true           # false: لا يبدأ إلا عندما تكتب start <name>
```

- المسارات نسبية، داخل المجلد، مع `/`. بدون `..` وبدون حرف قرص.
- السكربتات تُحمَّل بترتيب القائمة.
- كل ما يصل للاعبين (سكربتات اللاعب و`files`) نص، و**256 KiB** على الأكثر في المجموع.
- `ui_page` و`voice` يُقرآن (حتى تُحمَّل ملفات SixM) لكنهما لا يفعلان شيئاً بعد.
- المجلد الذي فيه `fxmanifest.lua` أو `__resource.lua` (مورد FiveM) يُرفض مع هذا السبب.

### package.toml (جديد في 0.24.0)

المجلد الذي فيه `package.toml` هو **حزمة** (package): حتى **32 MiB** و**4,096 ملفاً** للاعبين،
والصور والأصوات والخطوط مسموحة، وقوائم الملفات بالأنماط، وما تحتاجه الحزمة يُعرض على اللاعب قبل
أن يوافق.

```toml
name        = "shop"                  # يجب أن يكون اسم المجلد
version     = "1.2.0"
title       = "Corner Shop"           # يظهر للاعبين
description = "Buy food and tools"
authors     = ["Someone"]
server_scripts = ["server/main.luau"]
client_scripts = ["client/main.luau"]
files          = ["assets/*", "data/*.json", "**/*.ogg"]   # * و ? داخل الاسم، و ** للمجلدات
ui_page        = "ui/index.html"      # يُرسل؛ الصفحات لا تظهر في اللعبة بعد
autostart      = true

[client]                              # يظهر في صفحة Server Content عند اللاعب
ui    = ["hud"]                       # "hud" أو "web"
audio = true
input = []                            # "capture": يأخذ الماوس والأزرار ما دامت صفحته مفتوحة
natives = "none"                      # "none" أو "standard" أو "extended": يُقرأ ولا يُستعمل بعد
```

- أنواع الملفات المسموحة للاعبين: `.luau .lua .wasm .json .toml .txt .csv .html .css .js .png
  .jpg .webp .ogg .wav .ttf .otf`. أي شيء آخر (مثل `.exe` أو `.dll`) يجعل الحزمة مرفوضة.
- النمط الذي لا يطابق أي ملف يجعل الحزمة مرفوضة.
- سكربتات اللاعب يجب أن تكون نصاً بترميز UTF-8.
- `api` و`license` و`game_builds` و`depends` و`exports` و`[permissions]` و`[settings]` ومفتاحا
  `[client]` المسمّيان `fallback` و`storage` تُقرأ لكنها لا تفعل شيئاً بعد. أما `stream` (ملفات
  اللعبة) فمرفوض.

## 5. الواجهة البرمجية (API)

كل ما يلي تم التحقق منه في الكود. الدالة غير الموجودة هنا إما غير موجودة أصلاً، أو هي من دوال
"ليست بعد" في [القسم 12](#12-ما-ليس-في-vice-link-بعد).

### مشترك (السيرفر واللاعب)

| الاسم | ماذا يفعل |
|:--|:--|
| `resource` | اسم هذا المورد. |
| `SERVER` / `CLIENT` | قيمته `true` في ذلك الجانب. |
| `print(...)` | سطر في السجل: `[<name>] ...`. |
| `now()` | الثواني منذ بدأ المورد. |
| `on(event, fn)` | حدث محلي (انظر الأحداث أدناه). |
| `emit(event, ...)` | يطلق حدثاً محلياً في هذا المورد. |
| `net.on(event, fn)` | حدث من الجانب الآخر. على السيرفر تأخذ `fn` رقم اللاعب المرسِل أولاً. لا يُستقبل إلا الحدث الذي يستمع له المورد. |
| `register_command(name, fn, opts)` | الأمر `/name` يشغّل `fn(source, args, raw)`. الخيارات: `help` و`restricted` و`usage` و`details` و`complete`. انظر [القسم 10](#10-الأوامر). |
| `set_timeout(ms, fn)`، `set_interval(ms, fn)` | مؤقت؛ يرجع رقمه. |
| `clear_timer(id)` | يوقف مؤقتاً. |
| `json.encode(v)`، `json.decode(s)` | نص JSON. قيمة `null` في JSON هي `nil` في Luau. |

### السيرفر

| الاسم | ماذا يفعل |
|:--|:--|
| `players()` | كل اللاعبين: `{id, name, key, dimension, zone, pos, car}`. |
| `player(id)` | لاعب واحد، أو `nil`. `pos` هو `{x, y, z}` بعد أن يعرف السيرفر مكانه. `zone` اسم قديم لـ `dimension`. `car` دائماً `false` حالياً. |
| `net.emit(target, event, ...)` | حدث للاعب واحد، أو للجميع مع `-1`. |
| `notice(id, text)` | سطر من السيرفر للاعب واحد (500 حرف على الأكثر). |
| `kick(id, reason)` | يطرد لاعباً. يرجع `true` إذا كان موجوداً. |
| `is_admin(id)` | `true` للـ Admin والمالك (Owner) والـ console (`0`). |
| `commands()` | أوامر كل الموارد الشغالة. |
| `execute(line)` | يشغّل سطراً في الـ console بكل صلاحيات الـ console. |
| `store.get(key)`، `store.set(key, value)` | بيانات صغيرة محفوظة ([القسم 9](#9-حفظ-البيانات-store-وقاعدة-البيانات)). |
| `db.run`، `db.all`، `db.one`، `db.scalar`، `db.insert`، `db.transaction`، `db.NULL` | قاعدة بيانات SQLite ([القسم 9](#9-حفظ-البيانات-store-وقاعدة-البيانات)). |
| `world.get()` | `{hour, minute, minute_ms, weather, cycle, traffic, people}`. |
| `world.set_time(hour, minute)`، `world.set_weather(id)`، `world.freeze(on)` | ساعة السيرفر وطقسه ([القسم 8](#8-الوقت-والطقس)). |
| `set_zone(id, dimension)` | ينقل لاعباً إلى بُعد ([القسم 7](#7-الأبعاد)). |
| `world.area`، `world.inside`، `world.inspect`، `world.move`، `world.remove`، `world.watch` | المناطق ([القسم 6](#6-المناطق)). |

### اللاعب (في لعبة كل لاعب)

| الاسم | ماذا يفعل |
|:--|:--|
| `me()` | `{id, name}` لهذا اللاعب، أو `nil`. |
| `players()` | كل من في السيرفر: `{id, name}`، ومعهم هذا اللاعب. |
| `player(id)` | `{id, name, pos}`؛ وهذا اللاعب نفسه يأخذ أيضاً `heading` (الاتجاه). `pos` غير موجود حتى يصل مكان. |
| `roster_session()` | `{mode, latency}`: `mode` هو `"story"` أو `"free"`، و`latency` هو البنق بالملي ثانية. |
| `net.emit(event, ...)` | حدث إلى السيرفر. |
| `commands()` | أوامر الموارد التي يستطيع هذا اللاعب استعمالها. |
| `files.read(path)` | نص أحد الملفات النصية للمورد، أو `nil`. |
| `ui.notify(text)` | إشعار Vice Link على الشاشة (300 حرف على الأكثر). |
| `teleport.to(x, y, z, ground)` | ينقل هذا اللاعب إلى هناك عبر كاميرا السماء، مثل `/tp`. مع `ground = true` يبحث عن الأرض من الأعلى. |
| `teleport.busy()` | `true` ما دام نقل يجري. |
| `waypoint()` | نقطة الخريطة كـ `x, y, z`، أو لا شيء. |

### الأحداث

| الحدث | الجانب | ما يصل معه |
|:--|:--|:--|
| `resource_started` | الاثنان | اسم المورد |
| `resource_stopping` | الاثنان | لا شيء |
| `player_joined` | الاثنان | السيرفر: `{id, name, key, dimension, zone}`؛ اللاعب: `{id, name}` |
| `player_left` | الاثنان | مثل `player_joined` |
| `player_died` | السيرفر | اللاعب، ثم `{weapon, killer}` (`killer` فقط إذا عرف السيرفر أن لاعباً آخر قتله) |
| `tick` | اللاعب | لا شيء؛ في كل إطار |
| `server_notice` | اللاعب | نص إشعار من السيرفر |

الرسائل بين الجانبين تمر عبر `net.emit` و`net.on`. ابدأ أسماء أحداثك باسم المورد (`shop:buy`)، حتى
لا يختلط موردان.

## 6. المناطق

المنطقة كرة يراقبها السيرفر. تخبر سكربتك عندما يدخل لاعب أو يخرج.

```lua
local h, why = world.area({ all = true }, { x = 10, y = 20, z = 5 }, 8, "walk")
world.watch("enter", function(handle, id) notice(id, "Welcome to the shop") end)
world.watch("exit",  function(handle, id, why) print("left", id, why) end)
```

- `world.area(scope, pos, radius, mode)` يرجع رقماً للمنطقة (handle)، أو `nil` والسبب (`invalid`
  أو `limit`).
  - `scope`: `{all = true}` أو `{zone = n}` (بُعد واحد) أو `{player = id}` (ذلك اللاعب فقط).
  - `radius`: من 0.5 إلى 100 متر.
  - `mode`: `"walk"` (على القدمين) أو `"drive"` (في مقعد السائق) أو `"any"`.
- `world.inside(handle, id)` و`world.inspect(handle)` و`world.move(handle, pos)` و`world.remove(handle)`.
- `world.watch("enter" | "exit", fn)` يرجع دالة توقف المراقبة.
- الفحص خمس مرات في الثانية من الأماكن التي ترسلها ألعاب اللاعبين. الخروج يحتاج 0.5 متر بعد الحافة.
  المكان الأقدم من ثانيتين، أو اللاعب الميت، أو الحالة الخاطئة، يُحسب خارج المنطقة.
- 32 منطقة لكل مورد. لا يُرسم شيء في اللعبة.
- **المكان ليس دليلاً.** اللاعب يستطيع أن يغيّر لعبته. لا تعطِ مالاً بسبب المنطقة وحدها.

## 7. الأبعاد

البُعد (dimension) نسخة منفصلة من العالم في نفس السيرفر. اللاعبون في أبعاد مختلفة لا يرى بعضهم
بعضاً ولا يضرب بعضهم بعضاً. الدردشة وقائمة اللاعبين تصل للجميع.

- الكل يبدأ في البُعد `0`.
- `set_zone(id, dimension)` ينقل لاعباً (من 0 إلى 65535). يرجع `true` عند النجاح (أو إذا كان هناك
  أصلاً)، و`false` للاعب غير معروف أو رقم خاطئ.
- البُعد 0 وحده يشارك ناس الشوارع وسيارات اللعبة نفسها.
- اللاعب في سباق يبقى في بُعد السباق: `set_zone` يُتجاهل له، والسجل يقول ذلك.
- `player(id).dimension` يقول أين اللاعب.

## 8. الوقت والطقس

`world.set_time(hour, minute)` و`world.set_weather(id)` و`world.freeze(true أو false)` تجعل السيرفر
يملك الساعة والطقس.

- كل لعبة بنسخة 0.24.0 تتبعه من تلك اللحظة، ومنها لعبة أول لاعب. ومن يدخل لاحقاً يأخذ الوقت كما هو
  عندها.
- الساعة تتقدم دقيقة لعب كل ثانيتين، إلا إذا كانت مجمّدة. وتُرسل من جديد كل 30 ثانية حتى تتفق كل
  الألعاب.
- أرقام الطقس من 17 إلى 167 (أنواع الطقس في اللعبة).
- كل استدعاء يرجع `true`، أو `false` والسبب (مثلاً `hour 0-23, minute 0-59`).
- `world.get()` يعطي ساعة السيرفر. حتى يضبطها سكربت: `12:00` والطقس `"none"`، ولعبة أول لاعب تبقى
  مسؤولة عن الساعة كما كانت.
- مود بنسخة 0.22.0 لا يتبعه: ذلك اللاعب يبقى على ساعته وطقسه.
- إذا لم تستطع لعبة أن تضبط الساعة أو الطقس، يظهر في سجلها سطر `[world_env] WARN could not ...`،
  وتحاول من جديد.

## 9. حفظ البيانات: store وقاعدة البيانات

### store

`store.get(key)` و`store.set(key, value)` يحفظان بيانات صغيرة في `store.json` داخل مجلد المورد.
`store.set(key, nil)` يحذف المفتاح. الملف كله يُكتب دفعة واحدة، و4 MiB على الأكثر. ولا يُرسل للاعبين
أبداً.

### قاعدة البيانات (SQLite)

لكل مورد قاعدة بيانات خاصة به: `data/db/<name>.db` بجانب `server.ini`. يجب أن يكون اسم المورد بحروف
صغيرة.

```lua
db.run("CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, text TEXT)")
db.insert("INSERT INTO notes (text) VALUES (?)", { "hi" }, function(id, err) print(id, err) end)
db.all("SELECT * FROM notes WHERE id > @min", { min = 0 }, function(rows, err) print(#rows) end)
```

| الدالة | ماذا ترجع |
|:--|:--|
| `db.run(sql, values, cb)` | عدد الصفوف التي تغيّرت |
| `db.insert(sql, values, cb)` | رقم الصف الجديد |
| `db.all(sql, values, cb)` | قائمة صفوف |
| `db.one(sql, values, cb)` | صف واحد أو `nil` |
| `db.scalar(sql, values, cb)` | قيمة واحدة |
| `db.transaction(list, cb)` | `true`، أو `false` والسبب. `list` فيها نصوص SQL أو `{query = ..., values = ...}` |

- القيم: `?` بالترتيب، أو بالاسم (`@name` و`:name` و`$name`). و`db.NULL` هي NULL في SQL.
- الدالة الراجعة (callback) تأخذ الجواب، أو `nil` والخطأ. بدون دالة راجعة يصبح الفشل خطأً في
  الاستدعاء نفسه.
- الحدود: 1,000 صف، و16 KiB من SQL، و250 قيمة، و64 جملة في المعاملة الواحدة، وثانيتان لكل طلب،
  و1 GiB للملف. بدون `ATTACH` وبدون إضافات (extensions)؛ جداول المورد نفسه فقط.
- `db.thread` و`.await` و`MySQL.*` (oxmysql) غير موجودة: استعمل طريقة الدالة الراجعة.

## 10. الأوامر

```lua
register_command("give", function(source, args, raw) end, {
    help = "Give a player money",
    restricted = true,                -- فقط الـ Admin والمالك والـ console (على السيرفر)
    usage = "/give <id> <amount>",
    details = { "id: the player's id", "amount: dollars" },
    complete = { {}, { "100", "1000" } },   -- كلمات يعرضها Tab، قائمة لكل قيمة
})
```

- `source` هو رقم اللاعب، أو `0` للـ console.
- اللاعب يكتب `/give 3 100` في الدردشة. إذا كان عند مورد في لعبته هذا الأمر يُنفَّذ هناك أولاً؛ وإلا
  يذهب إلى السيرفر.
- في console السيرفر اكتب الأمر بدون `/`. يعمل كأن `source` هو `0`.
- الأمر `restricted` من لاعب ليس Admin يُرفض، مع إشعار وسطر في السجل.

### أوامر console السيرفر للموارد

| الأمر | ماذا يفعل |
|:--|:--|
| `resources` (أو `refresh`) | كل مجلد: شغال، أو متوقف، أو لماذا لا يستطيع أن يبدأ. |
| `start <name>` (أو `ensure <name>`) | يشغّله (من جديد إن كان شغالاً: اللاعبون يأخذون السكربتات الجديدة فوراً). |
| `stop <name>` | يوقفه. `stop` وحده ما زال يوقف السيرفر. |
| `restart <name>` | يقرؤه من جديد ويشغّله؛ لا يحتاج أحد أن يخرج. `restart` وحده أو مع رقم ما زال هو العد التنازلي للسيرفر. |
| `packages [list \| start \| stop \| restart <name>]` | نفس الأوامر تحت اسم واحد. |

## 11. الحدود والأمان

| | |
|:--|:--|
| استدعاء واحد على السيرفر | 256 MiB من الذاكرة، 500 ملي ثانية |
| استدعاء واحد عند اللاعب | 64 MiB من الذاكرة، 100 ملي ثانية |
| المؤقتات | 1,024 في نفس الوقت لكل مورد |
| سكربت سيرفر واحد | 8 MiB |
| جزء المورد الذي يصل للاعب | `resource.toml`: 256 KiB نصاً. `package.toml`: 32 MiB و4,096 ملفاً |
| التحميل | 1 MiB/s لكل لاعب، ولا أكثر من 48 قطعة تنتظر، حتى تمر رسائل اللعبة نفسها دائماً. إذا لم يصل أي بايت جديد خلال 30 ثانية تترك لعبة اللاعب تلك الحزمة وتقول السبب. |
| الأحداث من لاعب | 60 دفعة واحدة، ثم 20 في الثانية؛ كل واحد حتى 16 KiB. ما زاد يُهمل ويُسجَّل. |
| `notice` | 500 حرف |
| `execute` | 16 سطراً في الـ tick الواحد؛ الباقي ينتظر الـ tick التالي |
| `store.json` | 4 MiB |
| الأخطاء في السجل | أول 50 لكل مورد على السيرفر (20 في اللعبة)؛ بعدها تُعدّ فقط |

- السكربت الذي يطول تنفيذه يُوقف مع خطأ. المورد يبقى شغالاً.
- المورد الذي يفشل تحميله يُرفض، مع الملف والسطر والسبب.
- السكربتات بدون ملفات وبدون شبكة وبدون برامج أخرى. المكتبات المدمجة للقراءة فقط.

**قواعد الأمان لصنّاع المودات**

- **افحص كل شيء على السيرفر.** اللاعب يستطيع أن يغيّر لعبته ويرسل أي حدث. استعمل `source` الذي
  يعطيك إياه السيرفر، وليس رقماً داخل الحدث.
- **لا تضع أسراراً في سكربتات اللاعب أو في `files`.** كل لاعب يأخذ نسخة.
- `key` (حساب اللاعب) خاص: لا ترسله للاعبين أبداً.
- `execute` يشغّل سطراً بكل صلاحيات الـ console. لا تمرّر له نصاً كتبه لاعب.

## 12. ما ليس في Vice Link بعد

كل شيء آخر في مرجع SixM **موجود**، فالسكربت الذي يفحص `if x then` أو يتعامل مع `false` يستمر. وهو
يجيب كما يجيب SixM عندما لا تستطيع اللعبة أو السيرفر فعل الشيء (`false` أو `nil` أو `false` مع
`"not supported on Vice Link yet"` أو `nil, "unavailable"`). انتبه: `if spawn_car then` لا يكفي،
لأن الدالة موجودة؛ افحص ما ترجعه. السجل يذكر ما استعمله المورد، مرة واحدة:
`[res] <name> uses what Vice Link doesn't have yet: spawn_car, ui.page`.

| ليس في Vice Link بعد | لماذا |
|:--|:--|
| `spawn_car` و`remove_held_car` و`remove_object` | السيارات المشتركة في Vice Link تصنعها لعبة لاعب؛ السيرفر لا يستطيع صنع سيارة بعد. |
| `set_zone_ambient` | البُعد 0 وحده يشارك ناس اللعبة وسياراتها؛ الأبعاد الأخرى لا تفعل أبداً. |
| `world.set_traffic` و`world.set_people` و`world.set_minute_ms` | كل لعبة تبقي سياراتها وناسها؛ وسرعة الساعة ثابتة (دقيقة لعب كل ثانيتين). |
| `give_weapon` و`moderate` و`voice.*` و`chat.admin_tag` | لـ Vice Link أوامره الخاصة لهذه (`/give` و`/kick` و`/ban` والدردشة الصوتية). |
| `step_move_group` و`move_refused` و`world.supports` و`world.marker` و`world.route` و`world.place` | غير موصولة بخريطة Vice Link وفحوصاته بعد. |
| عند اللاعب: `skin.*` و`anim.*` و`car.*` و`god` و`health.*` و`map.marks` و`phone.*` و`text.*` و`input.*` و`voice.*` و`chat.*` و`playerblips.enable` و`race.*` و`execute` و`weapon_step` و`car_tool` | كل واحدة تحتاج وصلة خاصة بها داخل اللعبة واختباراً في اللعبة. |
| `ui.page` و`ui.show` و`ui.hide` و`ui.game_notice` وNUI (`SendNUIMessage` و`SetNuiFocus` ...) | تحتاج صفحات تُرسم داخل اللعبة. `ui_page` في الحزمة يُرسل لكنه لا يظهر. |
| `db.thread` و`.await` و`MySQL.*` (oxmysql) | استعمل طريقة الدالة الراجعة. |
| موارد FiveM (`fxmanifest.lua`) | لا تُقرأ بعد: تُرفض مع هذا السبب. |

لا يُحذف شيء قديم أبداً: المورد الذي يعمل على Vice Link الآن يعمل على كل نسخة لاحقة.

## 13. اختبار المود

1. **افحص المجلد:** `vicelink-server pkg check <folder>` يقرؤه كما سيقرؤه السيرفر، ويكتب `OK: ...`
   أو `Not loadable: <السبب>`.
2. **شغّله على سيرفر:** شغّل سيرفراً على جهازك (`vicelink-server --config server.ini`) وراقب الـ
   console. الأمر `resources` يعرض حالة كل مجلد وعدد أخطائه.
3. **اقرأ السجل:** `logs/server-<التاريخ>.log` بجانب `server.ini`. كل `print` موجود فيه كـ
   `[<name>] ...`، وكل تشغيل وإيقاف ورفض وخطأ كـ `[res] ...`.
4. **جرّبه تحت الحِمل:** اختبار الحِمل يشغّل سيرفراً خاصاً به مع مواردك وبوتات كثيرة، ويطبع أسطر
   السيرفر `[res]` و`[zone]` و`[content]` و`[refused]` ([LOADTEST.md](LOADTEST.md)):

   ```bash
   cargo build --release -p vicelink-mp-server --bin vicelink-server --example loadtest
   target/release/examples/loadtest --bots 20 --secs 60 --server-exe target/release/vicelink-server --resources resources
   ```

   تقريره يقول أيضاً كم بوتاً وصلته الساعة والطقس، وكم إشعاراً من السيرفر وصل.
5. **جرّبه في اللعبة** مع لاعبين اثنين على الأقل لكل ما يراه اللاعبون. سكربتات اللاعب تكتب في
   `ViceLink.log` عند اللاعب (أسطر `[res] ...`).

## 14. النشر للاعبين

اللاعبون لا يثبّتون شيئاً. عندما يدخلون، تأخذ لعبتهم جزء اللاعب من كل مورد شغال.

- موارد **resource.toml** تصل كرسائل نصية صغيرة؛ بدون سؤال.
- موارد **package.toml**: في أول مرة يرسل فيها سيرفر حزماً، تعرض صفحة **Server Content** عدد الحزم
  وحجمها وما ستفعله (تشغيل سكربتات، عرض قوائم، تشغيل أصوات...). **Allow and Join** يحمّلها، و**Leave
  Server** لا يأخذ شيئاً. ولا يُسأل اللاعب من جديد إلا إذا أراد نفس السيرفر أن يفعل أكثر من قبل.
- الملفات تُحفظ في `cache\objects` داخل مجلد بيانات Vice Link (عادةً `mods\ViceLink\`)، مشتركة بين كل
  السيرفرات، ويُفحص كل ملف (SHA-256) عند وصوله ومرة أخرى قبل تشغيله. المخزن (cache) يحفظ 2 GB على
  الأكثر؛ الأقدم يُحذف أولاً.
- `restart <name>` يرسل النسخة الجديدة فوراً؛ اللاعبون يحمّلون فقط الملفات التي تغيّرت.
- **المودات الأقدم:** مود بنسخة 0.22.0 ما زال يأخذ الموارد التي جزء اللاعب فيها نص صغير (256 KiB
  على الأكثر). ولا يأخذ الحزم الأكبر أو التي فيها صور أو أصوات؛ وسجل السيرفر يقول ذلك. والمود الذي لا
  يشغّل سكربتات لاعب لا يأخذ شيئاً، واللاعب يستطيع أن يلعب.

## 15. حل المشاكل

أسطر سجل السيرفر (الـ console و`logs/`):

| السطر | المعنى |
|:--|:--|
| `[res] N resource folders in ...` | السيرفر وجد مجلد `resources`. |
| `[res] <name> started: ...` | المورد يعمل. |
| `[res] <name> refused: <why>` | لم يبدأ: ملف إعداد خاطئ، ملف ناقص، خطأ في سكربت مع الملف والسطر، مفتاح غير معروف، مجلد FiveM... |
| `[res] <name>: autostart = false; type 'start <name>' to run it` | ينتظرك. |
| `[res] <name> error: ...` | خطأ في سكربت أثناء العمل. المورد يبقى شغالاً. |
| `[res] <name> uses what Vice Link doesn't have yet: ...` | انظر [القسم 12](#12-ما-ليس-في-vice-link-بعد). |
| `[res] /<cmd> (<name>) refused for id=N: admins only` | أمر `restricted` من لاعب ليس Admin. |
| `[res] dropped from id=N: <why>` | لاعب أرسل أحداثاً كثيرة جداً أو معطوبة. |
| `[res] set_zone for <player> (id=N) ignored: they are in a race` | انظر [القسم 7](#7-الأبعاد). |
| `[res] the server's clock and weather now: ...` | سكربت ضبط الوقت أو الطقس. |
| `[res] <name>: <player> (id=N) has an older mod (no file fetching): ...` | ذلك اللاعب لا يأخذ نسخة من حزمة كبيرة. |
| `[content] <player> (#N) wants N file(s), N queued` | لعبة لاعب تطلب ملفات حزمة. |
| `[content] <player> (#N) asked for a file this server does not have (...)` | غالباً أُعيد تشغيل مورد أثناء التحميل. |
| `[content] <player> (#N) has every file asked for (...)` | انتهى التحميل. |
| `[zone] <player> (#N) moved from zone 0x0 to zone 0x...` | لاعب غيّر البُعد. |
| `[refused] <player> (#N): <text>` | رُفض أمر سباق أو مبارزة، مع السبب الذي رآه اللاعب. |

أسطر سجل اللاعب (`mods\ViceLink\ViceLink.log`):

| السطر | المعنى |
|:--|:--|
| `[res] <name> started (N scripts, N files)` | جزء اللاعب يعمل. |
| `[res] <name>: N files, N KiB to check against the cache` | حزمة طلبت ملفاتها. |
| `[content] the player allowed this server's content` | اللاعب ضغط Allow and Join. |
| `[content] <name> ready: N files` | كل الملفات وصلت وفُحصت. |
| `[res] <name> not started: <why>` | رفضها اللاعب، أو ملف خاطئ، أو لم يصل شيء خلال 30 ثانية. |
| `[res] <name> refused: <why>` | سكربت لاعب لم يُحمَّل (الملف، السطر، السبب). |
| `[content] cache trimmed: ...` | ملفات قديمة خرجت من المخزن. |

**مشاكل شائعة**

- *"no resource.toml in the folder"*: الملف يجب أن يكون مباشرة في `resources/<name>/`.
- *"package.toml names it 'x', but its folder is 'y'"*: `name` يجب أن يطابق اسم المجلد.
- *"a resource with a database needs a lowercase name"*: غيّر اسم المجلد إلى حروف صغيرة.
- *لا يحدث شيء في اللعبة:* تأكد أن اللاعب عنده 0.24.0، وابحث عن أسطر `[res]` في `ViceLink.log` عنده.
- *النسخ الاحتياطية:* أمر `backup` في الـ console لا ينسخ `resources` ولا `data/db`. أما
  `vicelink-server update` و`deploy.sh` فينسخان مجلد البيانات كله قبل التحديث. انسخ `data/db`
  بنفسك والسيرفر متوقف.
