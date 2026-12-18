// SPDX-License-Identifier: GPL-3.0-or-later
//! The overlay's language (0.24.0): English, or Arabic.
//!
//! Text is translated where it is drawn and measured ([`tr`]), so every label is covered wherever
//! it is built, and names, chat and what a player types are drawn as they are (the `raw` draw
//! paths skip it). A phrase not in the tables stays English. Lookups are exact (after a leading
//! icon and surrounding spaces are set aside), then patterns with `{}` standing for a name or a
//! number, then each part of a `·` list on its own.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

#[cfg(not(test))]
static ARABIC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    static ARABIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Draw the overlay in Arabic (`true`) or English.
pub fn set_arabic(on: bool) {
    #[cfg(not(test))]
    ARABIC.store(on, std::sync::atomic::Ordering::Relaxed);
    #[cfg(test)]
    ARABIC.with(|a| a.set(on));
}

/// Is the overlay in Arabic?
pub fn arabic() -> bool {
    #[cfg(not(test))]
    return ARABIC.load(std::sync::atomic::Ordering::Relaxed);
    #[cfg(test)]
    return ARABIC.with(|a| a.get());
}

thread_local! {
    static RAW: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// While alive, [`tr`] leaves text as it is: names, chat and typed text are drawn inside one.
#[must_use = "text is raw only while the guard lives"]
pub struct Raw(());

impl Drop for Raw {
    fn drop(&mut self) {
        RAW.with(|r| r.set(r.get().saturating_sub(1)));
    }
}

/// Draw what follows as it is (until the guard drops).
pub fn raw() -> Raw {
    RAW.with(|r| r.set(r.get() + 1));
    Raw(())
}

/// Leads typed text that is measured and drawn in several steps (never drawn itself).
const TYPED: char = '\u{2060}';

/// `text` marked as typed by the player: [`tr`] passes it through unchanged and unmarked.
pub fn typed(text: &str) -> String {
    format!("{TYPED}{text}")
}

/// English phrase → Arabic.
const EXACT: &[(&str, &str)] = &[
    // Home and pages.
    ("Main Menu", "القائمة الرئيسية"),
    ("Online", "أونلاين"),
    ("Free roam with everyone on a server", "تجوّل حر مع الجميع على سيرفر"),
    ("Co-op Story", "القصة التعاونية"),
    ("Co-op", "تعاوني"),
    ("Play the story together, as Jason, Lucia or you", "العبوا القصة معاً: جيسون أو لوسيا أو شخصيتك"),
    ("Me", "أنا"),
    ("Your character, friends and account", "شخصيتك وأصدقاؤك وحسابك"),
    ("Server Browser", "قائمة السيرفرات"),
    ("Every server, yours marked", "كل السيرفرات، وسيرفرك معلَّم"),
    ("Every server in one list, sorted your way", "كل السيرفرات في قائمة واحدة، بالترتيب الذي تريده"),
    ("Join by Link", "الدخول برابط"),
    ("Join by Link or Address", "الدخول برابط أو عنوان"),
    ("Paste a friend's link or an address", "الصق رابط صديق أو عنواناً"),
    ("Host a Free Roam Game", "استضف لعبة تجوّل حر"),
    ("Friends join you, your IP stays hidden", "أصدقاؤك ينضمون إليك، وعنوانك يبقى مخفياً"),
    ("Host a Co-op Game", "استضف لعبة تعاونية"),
    ("Your story, friends join you", "قصتك، وأصدقاؤك ينضمون إليك"),
    ("Story Saves", "حفظ القصة"),
    ("Your saves by mission, with backups", "حفظك حسب المهمة، مع نسخ احتياطية"),
    ("Story Character", "شخصية القصة"),
    ("Switch between Jason, Lucia and yours", "بدّل بين جيسون ولوسيا وشخصيتك"),
    ("Jason, Lucia or your own character", "جيسون أو لوسيا أو شخصيتك"),
    ("The same list, Co-op servers are marked", "نفس القائمة، والسيرفرات التعاونية معلَّمة"),
    ("Who plays whom in this story", "من يلعب أي شخصية في هذه القصة"),
    ("Who do you play?", "بمن تلعب؟"),
    ("Switch to Online", "انتقل إلى أونلاين"),
    ("Leave and pick a free roam server", "اخرج واختر سيرفر تجوّل حر"),
    ("Switch to Co-op", "انتقل إلى التعاوني"),
    ("Leave and pick a story game", "اخرج واختر لعبة قصة"),
    ("Tools", "الأدوات"),
    ("Weapons, cars, waypoint, teleport", "أسلحة، سيارات، نقطة على الخريطة، انتقال"),
    ("Players", "اللاعبون"),
    ("Who is here, chat, scores", "من هنا، الدردشة، النقاط"),
    ("Events", "الفعاليات"),
    ("Races and 1v1 duels", "سباقات ومبارزات 1v1"),
    ("Your Server", "سيرفرك"),
    ("Link, status, stop hosting", "الرابط، الحالة، إيقاف الاستضافة"),
    ("Settings", "الإعدادات"),
    ("Keys, sound, voice", "المفاتيح، الصوت، المحادثة الصوتية"),
    ("Leave", "خروج"),
    ("Back to your own game", "العودة إلى لعبتك"),
    ("About", "حول"),
    ("Version and credits", "الإصدار والشكر"),
    ("Who you play as online", "بمن تلعب أونلاين"),
    ("Friends", "الأصدقاء"),
    ("Codes and who is playing", "الأكواد ومن يلعب الآن"),
    ("Account", "الحساب"),
    ("Signed in", "مسجَّل الدخول"),
    ("Sessions", "الجلسات"),
    ("Where you played, how long, who you met", "أين لعبت، وكم، ومن قابلت"),
    ("Pick him and the story follows you.", "اختره وتتبعك القصة."),
    ("Pick her and the story follows you.", "اخترها وتتبعك القصة."),
    ("Your own look, helping Jason and Lucia.", "شكلك الخاص، تساعد جيسون ولوسيا."),
    ("My Character", "شخصيتي"),
    ("Free", "متاح"),
    ("Play as", "العب بـ"),
    // Common words and buttons.
    ("Back", "رجوع"),
    ("Close", "إغلاق"),
    ("Done", "تم"),
    ("Paste", "لصق"),
    ("Cancel", "إلغاء"),
    ("Confirm", "تأكيد"),
    ("Change", "تغيير"),
    ("Switch", "تبديل"),
    ("Join", "دخول"),
    ("Open", "فتح"),
    ("Type", "اكتب"),
    ("Select", "اختيار"),
    ("Copy link", "نسخ الرابط"),
    ("Copy Link", "نسخ الرابط"),
    ("Copy address", "نسخ العنوان"),
    ("Star", "تفضيل"),
    ("Unstar", "إزالة التفضيل"),
    ("Password & join", "كلمة السر والدخول"),
    ("On", "تشغيل"),
    ("Off", "إيقاف"),
    ("ON", "تشغيل"),
    ("OFF", "إيقاف"),
    ("Delete", "حذف"),
    ("Keep", "إبقاء"),
    ("Ready", "جاهز"),
    ("Loading", "جارٍ التحميل"),
    ("One moment...", "لحظة..."),
    ("Checking...", "جارٍ التحقق..."),
    ("Status", "الحالة"),
    ("Network", "الشبكة"),
    ("Password", "كلمة السر"),
    ("Connect", "اتصال"),
    ("Reconnect", "إعادة الاتصال"),
    ("Disconnect", "قطع الاتصال"),
    ("Refresh", "تحديث"),
    ("Refresh list", "تحديث القائمة"),
    ("Search", "بحث"),
    ("Sort", "ترتيب"),
    ("Filters", "تصفية"),
    ("Quick Join", "دخول سريع"),
    ("Show", "عرض"),
    ("Tag", "وسم"),
    ("Any", "أي"),
    ("none", "لا شيء"),
    ("All", "الكل"),
    ("Favourites", "المفضلة"),
    ("Recent", "الأخيرة"),
    ("On my network", "على شبكتي"),
    ("Best ping", "أفضل بنق"),
    ("Worst ping", "أسوأ بنق"),
    ("Most players", "الأكثر لاعبين"),
    ("Fewest players", "الأقل لاعبين"),
    ("Has space", "فيه مكان"),
    ("My version", "إصداري"),
    ("No password", "بلا كلمة سر"),
    ("Hide empty", "إخفاء الفارغة"),
    ("Hide Empty", "إخفاء الفارغة"),
    ("Joinable only", "المتاحة فقط"),
    ("Joinable Only", "المتاحة فقط"),
    ("Hides red servers", "يخفي السيرفرات الحمراء"),
    ("A server, a player or a tag", "سيرفر أو لاعب أو وسم"),
    ("Server, player or tag", "سيرفر أو لاعب أو وسم"),
    ("Version", "الإصدار"),
    ("Help", "مساعدة"),
    ("Source", "المصدر"),
    ("Based on", "مبني على"),
    ("Profile", "الملف الشخصي"),
    ("Character", "الشخصية"),
    ("Chat", "الدردشة"),
    ("Console", "الطرفية"),
    ("Scoreboard", "لوحة النقاط"),
    ("Scoreboard (PvP)", "لوحة النقاط (PvP)"),
    ("Message", "رسالة"),
    ("Type a message, Enter to send", "اكتب رسالة، وEnter للإرسال"),
    ("Quick message", "رسالة سريعة"),
    ("Send quick message", "أرسل رسالة سريعة"),
    ("Chat with everyone", "دردش مع الجميع"),
    ("Kills and deaths", "القتل والموت"),
    ("Commands, players, server", "أوامر، لاعبون، سيرفر"),
    // Settings.
    ("Player Name", "اسم اللاعب"),
    ("Enter player name", "اكتب اسم اللاعب"),
    ("Nameplates", "أسماء اللاعبين فوقهم"),
    ("Vice Link Sounds", "أصوات Vice Link"),
    ("Player Blips", "علامات اللاعبين على الخريطة"),
    ("Menu Key", "مفتاح القائمة"),
    ("Chat Key", "مفتاح الدردشة"),
    ("Menu Position", "مكان القائمة"),
    ("Move menu", "تحريك القائمة"),
    ("Arrows move it, Enter keeps, Esc undoes", "الأسهم تحركها، Enter يثبت، Esc يتراجع"),
    ("Moving: arrows, Enter keeps, Esc undoes", "تحريك: الأسهم، Enter يثبت، Esc يتراجع"),
    ("Server Browser Position", "مكان قائمة السيرفرات"),
    ("Server Browser Size", "حجم قائمة السيرفرات"),
    ("Player Key (aim + press: their page)", "مفتاح اللاعب (صوّب واضغط: صفحته)"),
    ("Accept 1v1 Key", "مفتاح قبول 1v1"),
    ("Decline 1v1 Key", "مفتاح رفض 1v1"),
    ("Phone Key", "مفتاح الهاتف"),
    ("Next Seat Key", "مفتاح المقعد التالي"),
    ("Stop the car to change seats", "أوقف السيارة لتغيير المقعد"),
    ("No free seat", "لا يوجد مقعد فارغ"),
    ("Could not change seats", "تعذر تغيير المقعد"),
    ("1v1 Invite Sound (plays when picked)", "صوت دعوة 1v1 (يُسمع عند الاختيار)"),
    ("Controller Menu Combo", "أزرار القائمة في اليد"),
    ("Press a key (Esc cancels)", "اضغط مفتاحاً (Esc يلغي)"),
    ("Language", "اللغة"),
    ("You", "أنت"),
    ("Keys", "المفاتيح"),
    ("Sound", "الصوت"),
    ("Screen", "الشاشة"),
    ("Top-Left", "أعلى اليسار"),
    ("Top-Center", "أعلى الوسط"),
    ("Top-Right", "أعلى اليمين"),
    ("Left", "يسار"),
    ("Center", "الوسط"),
    ("Right", "يمين"),
    ("Bottom-Left", "أسفل اليسار"),
    ("Bottom-Center", "أسفل الوسط"),
    ("Bottom-Right", "أسفل اليمين"),
    // Hosting.
    ("Host", "استضافة"),
    ("Start Hosting", "ابدأ الاستضافة"),
    ("Stop Hosting", "أوقف الاستضافة"),
    ("Not hosting", "لا تستضيف"),
    ("Host Rules", "قواعد الاستضافة"),
    ("Host Settings", "إعدادات الاستضافة"),
    ("PvP, duels, world", "PvP، مبارزات، العالم"),
    ("Co-op (story world, Jason and Lucia)", "تعاوني (عالم القصة، جيسون ولوسيا)"),
    ("PvP (players can kill each other)", "PvP (اللاعبون يقتلون بعضهم)"),
    ("Shared NPCs (from your next host)", "شخصيات مشتركة (من استضافتك القادمة)"),
    ("Free Tools: weapons, cars, waypoint (next host)", "أدوات مجانية: أسلحة، سيارات، نقطة (الاستضافة القادمة)"),
    ("Set Time (everyone)", "ضبط الوقت (للجميع)"),
    ("Next Weather (everyone)", "الطقس التالي (للجميع)"),
    ("Freeze Time (everyone)", "إيقاف الوقت (للجميع)"),
    ("Server Password (next host)", "كلمة سر السيرفر (الاستضافة القادمة)"),
    ("Empty = anyone can join", "فارغة = أي أحد يدخل"),
    ("Empty World (no traffic / NPCs)", "عالم فارغ (بلا سيارات ولا مارة)"),
    ("Public", "عام"),
    ("Host Port", "منفذ الاستضافة"),
    ("Fights", "القتال"),
    ("World", "العالم"),
    ("Voice", "الصوت"),
    ("Public Server Browser", "قائمة السيرفرات العامة"),
    ("Public Server Warning", "تنبيه السيرفر العام"),
    ("Turn On Public", "اجعله عاماً"),
    ("Your IP address will be visible to everyone in the server browser.", "عنوان IP الخاص بك سيظهر للجميع في قائمة السيرفرات."),
    ("Your IP address will be visible to everyone in the server browser. Turn on Cloudflare Tunnel to hide it.", "عنوان IP الخاص بك سيظهر للجميع في قائمة السيرفرات. شغّل Cloudflare Tunnel لإخفائه."),
    ("Tunnel ready, your IP stays hidden", "النفق جاهز، وعنوانك يبقى مخفياً"),
    ("Cloudflare Tunnel on (public IP hidden)", "Cloudflare Tunnel يعمل (العنوان العام مخفي)"),
    // Browser.
    ("SERVER", "السيرفر"),
    ("PLAYERS", "اللاعبون"),
    ("PING", "البنق"),
    ("UP FOR", "يعمل منذ"),
    ("PVP", "PvP"),
    ("WORLD", "العالم"),
    ("CONNECTION", "الاتصال"),
    ("IN THIS SESSION", "في هذه الجلسة"),
    ("Can join", "تستطيع الدخول"),
    ("Joins, with limits", "يدخل، مع حدود"),
    ("Can't join", "لا تستطيع الدخول"),
    ("Can't join as is", "لا تستطيع الدخول هكذا"),
    ("Your network", "شبكتك"),
    ("IP hidden", "العنوان مخفي"),
    ("Direct", "مباشر"),
    ("Full", "ممتلئ"),
    ("LAN", "شبكة محلية"),
    ("Compatible", "متوافق"),
    ("Older server", "سيرفر أقدم"),
    ("Newer server", "سيرفر أحدث"),
    ("Other version", "إصدار آخر"),
    ("Limited", "محدود"),
    ("Banned", "محظور"),
    ("Unnamed", "بلا اسم"),
    ("No answer", "لا رد"),
    ("Under 80 ms", "أقل من 80 ms"),
    ("Shared people", "شخصيات مشتركة"),
    ("Players only", "اللاعبون فقط"),
    ("just now", "الآن"),
    ("Join with password", "ادخل بكلمة السر"),
    ("Needs the server's password", "يحتاج كلمة سر السيرفر"),
    ("This server is locked", "هذا السيرفر مقفل"),
    ("You are playing on this server now", "أنت تلعب على هذا السيرفر الآن"),
    ("You are here", "أنت هنا"),
    ("Co-op Story: pick Jason, Lucia or your own character", "القصة التعاونية: اختر جيسون أو لوسيا أو شخصيتك"),
    ("Locked: Enter asks for the password", "مقفل: Enter يطلب كلمة السر"),
    ("Needs an account on this server (sign in after you join)", "يحتاج حساباً على هذا السيرفر (سجّل بعد الدخول)"),
    ("Pick a server on the left to see everything about it", "اختر سيرفراً لترى كل شيء عنه"),
    ("No public servers right now", "لا سيرفرات عامة الآن"),
    ("Host a game, or join a friend by link", "استضف لعبة، أو ادخل عند صديق برابط"),
    ("That's every server. Refresh to look again.", "هذه كل السيرفرات. حدّث لتبحث مجدداً."),
    ("Leave this server and join that one?", "تخرج من هذا السيرفر وتدخل ذاك؟"),
    ("Leave and Join", "اخرج وادخل"),
    ("Switch Server", "تبديل السيرفر"),
    ("Link or address", "رابط أو عنوان"),
    ("Link or Address", "رابط أو عنوان"),
    ("Paste link or IP:port (Ctrl+V)", "الصق رابطاً أو IP:port (Ctrl+V)"),
    ("Only if the server has one", "فقط إن كان للسيرفر واحدة"),
    ("Up to date", "محدَّث"),
    ("What's new", "الجديد"),
    ("Could not load the news", "تعذّر تحميل الأخبار"),
    ("no answer from the news server", "لا رد من سيرفر الأخبار"),
    ("New menus are here", "القوائم الجديدة وصلت"),
    ("Type the server's password first", "اكتب كلمة سر السيرفر أولاً"),
    ("You are already on this server", "أنت على هذا السيرفر"),
    ("That server left the list", "هذا السيرفر خرج من القائمة"),
    ("Quick Join: no servers yet", "دخول سريع: لا سيرفرات بعد"),
    ("Quick Join: you are already on the best server", "دخول سريع: أنت على أفضل سيرفر"),
    ("Quick Join: that server left the list", "دخول سريع: هذا السيرفر خرج من القائمة"),
    ("The server asks you to sign in after you join", "السيرفر يطلب تسجيل الدخول بعد الدخول"),
    // In a session.
    ("Server", "السيرفر"),
    ("Your ping", "البنق عندك"),
    ("Your role", "دورك"),
    ("You can", "تستطيع"),
    ("Show the rules", "اعرض القواعد"),
    ("Back to story mode", "العودة لوضع القصة"),
    ("Rules", "القواعد"),
    ("Server Rules", "قواعد السيرفر"),
    ("I Agree", "أوافق"),
    ("I agree", "أوافق"),
    ("Leave Server", "اخرج من السيرفر"),
    ("You play by these rules on this server", "تلعب بهذه القواعد على هذا السيرفر"),
    ("Server Content", "محتوى السيرفر"),
    ("Allow and Join", "اسمح وادخل"),
    ("Downloads what it needs; asked again only if it wants more", "ينزّل ما يحتاجه، ويسألك مجدداً فقط إن أراد المزيد"),
    ("Server Account", "حساب السيرفر"),
    ("Account Name", "اسم الحساب"),
    ("Sign In", "تسجيل الدخول"),
    ("Make Account", "إنشاء حساب"),
    ("Sign in with Fluxer", "سجّل الدخول بـ Fluxer"),
    ("Sign Out", "تسجيل الخروج"),
    ("Not signed in", "غير مسجَّل"),
    ("Signing in...", "جارٍ تسجيل الدخول..."),
    ("Report", "بلاغ"),
    ("What happened", "ماذا حدث"),
    ("Enter sends the report to the staff", "Enter يرسل البلاغ للمشرفين"),
    ("Nobody else is here", "لا أحد غيرك هنا"),
    ("Nobody else is here yet", "لا أحد غيرك هنا بعد"),
    ("No players in session", "لا لاعبين في الجلسة"),
    ("Not in a session", "لست في جلسة"),
    ("Kick", "طرد"),
    ("Mute", "كتم"),
    ("Unmute", "إلغاء الكتم"),
    ("Mute for", "كتم لمدة"),
    ("Ban for", "حظر لمدة"),
    ("Ban reason", "سبب الحظر"),
    ("Go to", "اذهب إليه"),
    ("Ask to go to", "اطلب الذهاب إليه"),
    ("Bring here", "أحضره هنا"),
    ("Spectate (go there hidden)", "مشاهدة (اذهب مخفياً)"),
    ("Stop spectating", "أوقف المشاهدة"),
    ("Invisible", "مخفي"),
    ("Other players stop getting your position", "اللاعبون لا يرون موقعك"),
    ("Teleport to Player", "انتقل إلى اللاعب"),
    ("Add Friend", "أضف صديقاً"),
    ("Remove Friend", "احذف الصديق"),
    ("Challenge to 1v1", "تحدَّ في 1v1"),
    ("Time here", "الوقت هنا"),
    ("Kills / deaths", "القتل / الموت"),
    ("Money", "المال"),
    ("Weapons", "الأسلحة"),
    ("Ask again", "اسأل مجدداً"),
    ("Moderation", "الإشراف"),
    ("Staff", "المشرفون"),
    ("Staff log", "سجل المشرفين"),
    ("Bans", "المحظورون"),
    ("Logs", "السجلات"),
    ("Vice Link skipped an error; the game is safe. Type /sendlogs to send logs to fix it", "تجاوز Vice Link خطأً واللعبة بأمان. اكتب /sendlogs لإرسال السجلات وإصلاحه"),
    ("A Vice Link feature closed the game last time, so it is off now. Type /sendlogs to send logs to fix it", "ميزة من Vice Link أغلقت اللعبة في المرة الماضية، لذلك أُطفئت الآن. اكتب /sendlogs لإرسال السجلات وإصلاحها"),
    ("That command hit a server error and was skipped. The server keeps running; the owner can send the log to fix it", "هذا الأمر واجه خطأ في السيرفر وتم تجاوزه. السيرفر يعمل؛ يمكن لصاحبه إرسال السجل لإصلاحه"),
    // Tools.
    ("Teleport to Waypoint", "انتقل إلى النقطة"),
    ("Through the sky, lands on the ground", "عبر السماء، وتنزل على الأرض"),
    ("Teleport Locations", "أماكن الانتقال"),
    ("Hidden worlds outside the map", "عوالم مخفية خارج الخريطة"),
    ("The zombie city", "مدينة الزومبي"),
    ("The rooftop city", "مدينة الأسطح"),
    ("The puzzle island", "جزيرة الألغاز"),
    ("The hunting grounds", "أرض الصيد"),
    ("Weapon List", "قائمة الأسلحة"),
    ("Pick any weapon", "اختر أي سلاح"),
    ("Give Weapon Set", "أعطني طقم أسلحة"),
    ("Save My Loadout", "احفظ أسلحتي"),
    ("Load Saved Loadout", "حمّل أسلحتي المحفوظة"),
    ("Remove All Weapons", "احذف كل الأسلحة"),
    ("Spawn a Car", "أحضر سيارة"),
    ("My Saved Cars", "سياراتي المحفوظة"),
    ("Save This Car", "احفظ هذه السيارة"),
    ("Repair This Car", "أصلح هذه السيارة"),
    ("Delete This Car", "احذف هذه السيارة"),
    ("Tune This Car", "عدّل هذه السيارة"),
    ("Paint, wheels, parts", "الطلاء، العجلات، القطع"),
    ("Travel", "التنقل"),
    ("Cars", "السيارات"),
    ("Paint", "الطلاء"),
    ("Livery", "الرسمة"),
    ("Stock", "الأصلي"),
    ("Factory Look", "شكل المصنع"),
    ("More Parts", "قطع أخرى"),
    ("Nothing saved yet", "لا شيء محفوظ بعد"),
    ("This server does not allow the tools", "هذا السيرفر لا يسمح بالأدوات"),
    ("Not during a match", "ليس أثناء المباراة"),
    // Events.
    ("Races", "السباقات"),
    ("1v1 Duels", "مبارزات 1v1"),
    ("Race", "سباق"),
    ("Lobby", "الانتظار"),
    ("Racers", "المتسابقون"),
    ("Laps", "اللفات"),
    ("Track's own", "حسب المسار"),
    ("Sprint (A to B)", "سرعة (من أ إلى ب)"),
    ("1 lap", "لفة واحدة"),
    ("Take Me to My Grid Spot", "خذني إلى مكاني على خط البداية"),
    ("I'm Ready (in a car at my spot)", "أنا جاهز (في سيارة بمكاني)"),
    ("Invite Players", "ادعُ لاعبين"),
    ("Ask Again Who Did Not Answer", "اسأل مجدداً من لم يرد"),
    ("Start Now (2 or more ready)", "ابدأ الآن (2 جاهزان أو أكثر)"),
    ("Leave the Race", "اخرج من السباق"),
    ("Not This Time", "ليس هذه المرة"),
    ("Open a Race", "افتح سباقاً"),
    ("Open a Race on a Track", "افتح سباقاً على مسار"),
    ("Quick Race to My Map Waypoint", "سباق سريع إلى نقطتي على الخريطة"),
    ("Make a Track", "اصنع مساراً"),
    ("How it works", "كيف يعمل"),
    ("Invite, drive to your spot, 3-2-1, GO", "ادعُ، اذهب لمكانك، 3-2-1، انطلق"),
    ("Challenge a Player", "تحدَّ لاعباً"),
    ("Challenge a player: first to the kill count wins", "تحدَّ لاعباً: أول من يصل لعدد القتل يفوز"),
    ("Duel Rules (your server)", "قواعد المبارزة (سيرفرك)"),
    ("3-2-1, then each kill is a point", "3-2-1، ثم كل قتل نقطة"),
    ("Tracks, quick races to your waypoint, invitations", "مسارات، سباقات سريعة لنقطتك، دعوات"),
    ("Who Can Join", "من يستطيع الدخول"),
    ("Anyone (told to all)", "أي أحد (يُعلَن للجميع)"),
    ("Only who I invite", "فقط من أدعوه"),
    ("Races are off on this server", "السباقات متوقفة على هذا السيرفر"),
    ("1v1 duels are off on this server", "مبارزات 1v1 متوقفة على هذا السيرفر"),
    ("Give Up This Duel", "انسحب من المبارزة"),
    ("Fight", "قتال"),
    ("Kills to Win", "القتل للفوز"),
    ("Time Limit", "حد الوقت"),
    ("Arena Size", "حجم الساحة"),
    ("Your Own", "أسلحتك"),
    ("No limit", "بلا حد"),
    ("Set a waypoint on the map first: it is the finish", "ضع نقطة على الخريطة أولاً: هي خط النهاية"),
    ("Your grid spot is not known yet", "مكانك على خط البداية غير معروف بعد"),
    // Story saves.
    ("Your Story Saves", "حفظ قصتك"),
    ("YOUR STORY SAVES", "حفظ قصتك"),
    ("No story saves yet", "لا حفظ قصة بعد"),
    ("No backups yet", "لا نسخ احتياطية بعد"),
    ("Back up", "نسخة احتياطية"),
    ("Close the game first", "أغلق اللعبة أولاً"),
    ("Not from here", "ليس من هنا"),
    // HUD.
    ("VICE LINK", "VICE LINK"),
    ("MULTIPLAYER", "متعدد اللاعبين"),
    ("HOST", "مستضيف"),
    ("PLAYER", "لاعب"),
    ("SERVER ANNOUNCEMENT", "إعلان السيرفر"),
    ("SCOREBOARD", "لوحة النقاط"),
    ("KILLS", "قتل"),
    ("DEATHS", "موت"),
    ("Nobody here yet", "لا أحد هنا بعد"),
    ("joined the game", "انضم إلى اللعبة"),
    ("left the game", "خرج من اللعبة"),
    ("timed out", "انقطع اتصاله"),
    ("was kicked", "طُرد"),
    ("Restarting\u{2026}", "إعادة التشغيل\u{2026}"),
    ("Reconnecting\u{2026}", "إعادة الاتصال\u{2026}"),
    ("The server is restarting now", "السيرفر يُعاد تشغيله الآن"),
    ("You will be back in a moment", "ستعود بعد لحظة"),
    ("Server update", "تحديث السيرفر"),
    ("Server restart", "إعادة تشغيل السيرفر"),
    ("Server shutting down", "السيرفر يُغلق"),
    ("FIGHT", "قاتل"),
    ("VICTORY", "فوز"),
    ("DEFEAT", "خسارة"),
    ("GO", "انطلق"),
    ("RACE INVITE", "دعوة سباق"),
    ("OPEN RACE", "سباق مفتوح"),
    ("LOBBY", "الانتظار"),
    ("RESULTS", "النتائج"),
    ("TELEPORT REQUEST", "طلب انتقال"),
    ("CHALLENGE", "تحدٍّ"),
    ("Accept", "قبول"),
    ("Decline", "رفض"),
    ("Not now", "ليس الآن"),
    ("They appear next to you", "يظهر بجانبك"),
    ("Everyone finished", "الكل أنهى"),
    ("Stop the car to open the menu", "أوقف السيارة لتفتح القائمة"),
    ("No microphone found", "لا يوجد ميكروفون"),
    ("That place did not load: try again", "المكان لم يُحمَّل: حاول مجدداً"),
    ("Come here!", "تعال هنا!"),
    ("Follow me", "اتبعني"),
    ("Wait for me", "انتظرني"),
    ("On my way", "في الطريق"),
    ("Watch out!", "انتبه!"),
    ("Need a ride", "أحتاج توصيلة"),
    ("Ready?", "جاهز؟"),
    // Key hint lists (each `·` part on its own).
    ("Up/Down picks", "أعلى/أسفل للاختيار"),
    ("Enter acts", "Enter للتنفيذ"),
    ("Left/Right changes (on the tabs: switches)", "يسار/يمين للتغيير (على الألسنة: تبديل)"),
    ("Esc goes back", "Esc للرجوع"),
    ("Enter runs", "Enter للتشغيل"),
    ("Up/Down history", "أعلى/أسفل للسجل"),
    ("Left/Right tabs", "يسار/يمين للألسنة"),
    ("PgUp/PgDn scroll", "PgUp/PgDn للتمرير"),
    ("Tab completes", "Tab للإكمال"),
    ("Esc closes", "Esc للإغلاق"),
    // Team Deathmatch (0.25.0).
    ("YOUR TEAM", "فريقك"),
    ("ENEMY", "العدو"),
    ("TEAM DEATHMATCH", "قتال الفرق"),
    ("Team Deathmatch", "قتال الفرق"),
    ("Waiting for players", "بانتظار اللاعبين"),
    ("GET READY", "استعد"),
    ("DRAW", "تعادل"),
    ("YOUR TEAM TAKES THE LEAD", "فريقك يتقدم"),
    ("THE ENEMY TAKES THE LEAD", "العدو يتقدم"),
    ("ONE MINUTE LEFT", "بقيت دقيقة واحدة"),
    ("ENEMY DOWN", "سقط عدو"),
    ("YOU SWITCHED TEAMS", "انتقلت إلى الفريق الآخر"),
    ("Your team in blue, the enemy in red", "فريقك بالأزرق، والعدو بالأحمر"),
    ("ready", "جاهز"),
    ("Two teams, one map: first to the kill count wins", "فريقان وخريطة واحدة: أول فريق يصل لعدد القتل يفوز"),
    ("Team Deathmatch is off on this server", "قتال الفرق مغلق في هذا السيرفر"),
    ("From your next spawn", "من ظهورك القادم"),
    ("Switch Team", "بدّل الفريق"),
    ("I'm Ready", "أنا جاهز"),
    ("Start Now (organizer)", "ابدأ الآن (المنظّم)"),
    ("Leave the Match", "اترك المباراة"),
    ("Call It Off (organizer or staff)", "ألغِ المباراة (المنظّم أو الإدارة)"),
    ("Join the Match", "انضم إلى المباراة"),
    ("Open a Match in the Zombie City", "افتح مباراة في مدينة الزومبي"),
    ("Open a Match on Another Map", "افتح مباراة على خريطة أخرى"),
    ("Map name", "اسم الخريطة"),
    ("List This Server's Maps", "اعرض خرائط هذا السيرفر"),
    ("Make a Map", "اصنع خريطة"),
    ("Two teams, 3-2-1, first to the kill count wins", "فريقان، 3-2-1، أول من يصل لعدد القتل يفوز"),
    ("1. Name It", "1. سمِّها"),
    ("Go to Street Trash III", "اذهب إلى Street Trash III"),
    ("The zombie city, outside the map", "مدينة الزومبي، خارج الخريطة"),
    ("2. Team 1 Spawn Here", "2. نقطة ظهور للفريق 1 هنا"),
    ("Where you stand, facing your way", "حيث تقف، وباتجاه نظرك"),
    ("3. Team 2 Spawn Here", "3. نقطة ظهور للفريق 2 هنا"),
    ("On the other side", "في الجهة الأخرى"),
    ("Spawn for Either Team Here", "نقطة ظهور لأي فريق هنا"),
    ("Used by whoever is safest there", "يظهر فيها الأكثر أماناً هناك"),
    ("Border Corner Here", "زاوية للحدود هنا"),
    ("Walk round the edge: 3 corners or more", "امشِ حول الحافة: 3 زوايا أو أكثر"),
    ("Remove the Last Point", "احذف آخر نقطة"),
    ("4. Save the Map", "4. احفظ الخريطة"),
    ("Drop It", "تخلَّ عنها"),
    ("Each point keeps where you stand and the way you face", "كل نقطة تحفظ مكانك واتجاه نظرك"),
    ("In a match", "في مباراة"),
    ("Match open", "مباراة مفتوحة"),
    ("Choose a character (Profile) to play a match", "اختر شخصية (الملف الشخصي) لتلعب مباراة"),
    // The phone (0.25.0).
    ("Incoming call", "مكالمة واردة"),
    ("Calling\u{2026}", "جارٍ الاتصال\u{2026}"),
    ("On call", "في مكالمة"),
    ("Answer", "رد"),
    ("Hang up", "إنهاء"),
    ("Cash", "نقداً"),
    ("Bank", "البنك"),
    ("Wallet", "المحفظة"),
    ("Messages", "الرسائل"),
    ("Nothing here yet", "لا شيء هنا بعد"),
];

/// Patterns: `{}` is a name or a number, kept as it is; `{0}`, `{1}` place them in Arabic.
const PATTERNS: &[(&str, &str)] = &[
    ("TO {}", "إلى {0}"),
    ("{} opened a match", "{0} فتح مباراة"),
    ("first to {} kills", "أول من يصل {0} قتل"),
    ("Weapons: {}", "الأسلحة: {0}"),
    ("Your team {} - {} Enemy", "فريقك {0} - {1} العدو"),
    ("Best: {}", "الأفضل: {0}"),
    ("BACK TO THE FIGHT  {}", "عد إلى القتال  {0}"),
    ("{} KILLS TO WIN", "{0} قتل للفوز"),
    ("{} joined the game", "{0} انضم إلى اللعبة"),
    ("{} left the game", "{0} خرج من اللعبة"),
    ("{} timed out", "{0} انقطع اتصاله"),
    ("{} was kicked", "{0} طُرد"),
    ("Hosted by {}", "يستضيفه {0}"),
    ("{} here", "{0} هنا"),
    ("1 friend on", "صديق واحد متصل"),
    ("{} friends on", "{0} أصدقاء متصلون"),
    ("Option {} of {}", "خيار {0} من {1}"),
    ("Look {} of {}", "شكل {0} من {1}"),
    ("First to {} kills", "أول من يصل {0} قتل"),
    ("First to {}", "أول من يصل {0}"),
    ("{} servers", "{0} سيرفرات"),
    ("1 server", "سيرفر واحد"),
    ("{} players online", "{0} لاعبين متصلون"),
    ("{} servers up", "{0} سيرفرات تعمل"),
    ("{} shown", "{0} معروضة"),
    ("updated {}", "حُدِّث {0}"),
    ("{} min ago", "قبل {0} دقيقة"),
    ("{} s ago", "قبل {0} ثانية"),
    ("{} laps", "{0} لفات"),
    ("peak {} today", "الذروة اليوم {0}"),
    ("{} more", "{0} آخرون"),
    ("{} ready of {}", "{0} جاهز من {1}"),
    ("All {}", "الكل {0}"),
    ("Favourites {}", "المفضلة {0}"),
    ("Recent {}", "الأخيرة {0}"),
    ("On my network {}", "على شبكتي {0}"),
    ("{} min", "{0} دقيقة"),
    ("Signed in as {}", "مسجَّل باسم {0}"),
    ("Connecting to {}", "جارٍ الاتصال بـ {0}"),
    ("Connected to {}", "متصل بـ {0}"),
    ("Disconnected: {}", "انقطع الاتصال: {0}"),
    ("{} is now the host", "{0} صار المستضيف"),
    ("{} invites you to race", "{0} يدعوك لسباق"),
    ("{} challenges you", "{0} يتحداك"),
    ("Killed by {}", "قتلك {0}"),
    ("Killed by", "قتلك"),
    ("You died", "متّ"),
    ("Teleporting to", "جارٍ الانتقال إلى"),
    ("Back as {}", "تعود باسم {0}"),
    ("Coming back...", "تعود الآن..."),
    ("Loading the area...", "جارٍ تحميل المنطقة..."),
    ("Here", "وصلت"),
    ("Join {}'s Race: {}", "ادخل سباق {0}: {1}"),
    ("Invite Everyone Here ({})", "ادعُ كل من هنا ({0})"),
    ("Leave {} and join {}?", "تخرج من {0} وتدخل {1}؟"),
    ("Server is full ({}/{})", "السيرفر ممتلئ ({0}/{1})"),
    ("Needs {}", "يحتاج {0}"),
    ("v{} available", "الإصدار v{0} متاح"),
    ("Drive to your grid spot: {}", "اذهب لمكانك على خط البداية: {0}"),
    ("{} whispers: {}", "{0} يهمس: {1}"),
];

fn exact() -> &'static HashMap<&'static str, &'static str> {
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| EXACT.iter().copied().collect())
}

/// `pattern` (with `{}` holes) against `s`: the holes' texts, each non-empty.
fn holes<'a>(pattern: &str, s: &'a str) -> Option<Vec<&'a str>> {
    let parts: Vec<&str> = pattern.split("{}").collect();
    let mut rest = s.strip_prefix(parts[0])?;
    let mut caps = Vec::new();
    for (i, lit) in parts.iter().enumerate().skip(1) {
        let at = if i + 1 == parts.len() {
            if lit.is_empty() { rest.len() } else { rest.strip_suffix(lit).map(str::len)? }
        } else {
            rest.find(lit).filter(|_| !lit.is_empty())?
        };
        if at == 0 {
            return None;
        }
        caps.push(&rest[..at]);
        rest = &rest[at + lit.len()..];
    }
    if parts.len() > 1 && !rest.is_empty() {
        return None;
    }
    Some(caps)
}

fn one(core: &str) -> Option<String> {
    if let Some(t) = exact().get(core) {
        return Some((*t).to_owned());
    }
    for (pat, out) in PATTERNS {
        if !pat.contains("{}") {
            if *pat == core {
                return Some((*out).to_owned());
            }
            continue;
        }
        if let Some(caps) = holes(pat, core) {
            let mut s = (*out).to_owned();
            for (i, c) in caps.iter().enumerate() {
                // A hole that is itself a known phrase ("just now") is translated too.
                let c = exact().get(c).copied().unwrap_or(c);
                s = s.replace(&format!("{{{i}}}"), c);
            }
            return Some(s);
        }
    }
    None
}

fn is_icon(c: char) -> bool {
    ('\u{E000}'..='\u{F8FF}').contains(&c)
}

/// `text` in the overlay's language: unchanged in English, or with no translation.
pub fn tr(text: &str) -> Cow<'_, str> {
    // Marked typed text ([`typed`]) is drawn as it is, in every language.
    if let Some(rest) = text.strip_prefix(TYPED) {
        return Cow::Borrowed(rest);
    }
    if !arabic() || text.is_empty() || RAW.with(|r| r.get()) > 0 {
        return Cow::Borrowed(text);
    }
    // Set aside: a leading icon, spaces, the arrows and brackets of a value ("<  On  >").
    let head_len = text.len() - text.trim_start_matches(|c: char| is_icon(c) || matches!(c, ' ' | '\u{2039}' | '<' | '[')).len();
    let tail_len = text.len() - text.trim_end_matches([' ', '\u{203A}', '>', ']', ':']).len();
    if head_len + tail_len >= text.len() {
        return Cow::Borrowed(text);
    }
    let (head, core, tail) = (&text[..head_len], &text[head_len..text.len() - tail_len], &text[text.len() - tail_len..]);
    if let Some(t) = one(core) {
        return Cow::Owned(format!("{head}{t}{tail}"));
    }
    // A `·` list: each part on its own, the separators kept.
    if core.contains('\u{00B7}') {
        let mut out = String::with_capacity(core.len() * 2);
        let mut changed = false;
        for (i, part) in core.split('\u{00B7}').enumerate() {
            if i > 0 {
                out.push('\u{00B7}');
            }
            let lead = &part[..part.len() - part.trim_start().len()];
            let trail = &part[part.trim_end().len()..];
            let mid = part.trim();
            match one(mid) {
                Some(t) => {
                    changed = true;
                    out.push_str(lead);
                    out.push_str(&t);
                    out.push_str(trail);
                }
                None => out.push_str(part),
            }
        }
        if changed {
            return Cow::Owned(format!("{head}{out}{tail}"));
        }
    }
    Cow::Borrowed(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_is_untouched_and_arabic_translates_labels_patterns_and_lists() {
        set_arabic(false);
        assert_eq!(tr("Settings"), "Settings");
        set_arabic(true);
        assert_eq!(tr("Settings"), "الإعدادات");
        // A leading icon and a trailing chevron stay where they are.
        assert_eq!(tr("\u{E020}Settings"), "\u{E020}الإعدادات");
        assert_eq!(tr("none  \u{203A}"), "لا شيء  \u{203A}", "the chevron stays after it");
        // Names and numbers ride through patterns.
        assert_eq!(tr("Kai joined the game"), "Kai انضم إلى اللعبة");
        assert_eq!(tr("Option 3 of 12"), "خيار 3 من 12");
        assert_eq!(tr("12 here"), "12 هنا");
        assert_eq!(tr("First to 5 kills"), "أول من يصل 5 قتل");
        assert_eq!(tr("سارة joined the game"), "سارة انضم إلى اللعبة");
        // Lists: each part, separators kept.
        assert_eq!(tr("7 servers up \u{00B7} 41 players online \u{00B7} updated just now"), "7 سيرفرات تعمل \u{00B7} 41 لاعبين متصلون \u{00B7} حُدِّث الآن");
        // Arabic text and unknown phrases pass through.
        assert_eq!(tr("مرحبا"), "مرحبا");
        assert_eq!(tr("Sunset Drive Free Roam"), "Sunset Drive Free Roam");
        assert_eq!(tr("\u{2039}  On  \u{203A}"), "\u{2039}  تشغيل  \u{203A}");
        assert_eq!(tr("[Off]"), "[إيقاف]");
        {
            let _raw = raw();
            assert_eq!(tr("Ready"), "Ready", "a player named Ready keeps the name");
        }
        assert_eq!(tr("Ready"), "جاهز");
        assert_eq!(tr(&typed("Ready")), "Ready");
        set_arabic(false);
        assert_eq!(tr(&typed("Ready")), "Ready", "the mark never shows in English either");
        set_arabic(true);
        // A pattern never matches an empty hole.
        assert_eq!(tr(" here"), " here");
        set_arabic(false);
    }

    #[test]
    fn every_translation_is_arabic_and_every_key_is_unique() {
        let mut seen = std::collections::HashSet::new();
        for (en, ar) in EXACT {
            assert!(seen.insert(*en), "duplicate {en:?}");
            assert!(crate::arabic::has_rtl(ar) || ar.chars().all(|c| c.is_ascii()), "{en:?} -> {ar:?}");
            for c in crate::arabic::shape(ar).chars() {
                assert!(!crate::arabic::is_rtl(c) || crate::arabic::atlas_chars().contains(&c) || matches!(c, '\u{0621}'..='\u{064A}'), "{c:?} in {ar:?} not baked");
            }
        }
    }
}
