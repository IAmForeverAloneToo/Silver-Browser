//! `Intl.RelativeTimeFormat` (ECMA-402 section 18): "in 5 minutes", "3
//! days ago" and "yesterday". The patterns are `icu_experimental`'s; the
//! number in one is written as `Intl.NumberFormat` writes it, and its
//! plural category is the one `Intl.PluralRules` gives.

use icu_experimental::provider::Baked;
use icu_experimental::relativetime::provider as data;
use icu_locale::Locale;
use icu_provider::marker::ErasedMarker;
use icu_provider::prelude::*;
use writeable::Writeable;

use super::{Cache, Digits, Num, finite, format_number, locale_of, plural_rules};

/// Stands for the number while its pattern is written: a private-use
/// character no pattern has.
const NUMBER: &str = "\u{e000}";

/// The data of `unit` at `width`, by the marker that has it.
macro_rules! load {
    ($unit:expr, $width:expr, $locale:expr, $($name:literal: $long:ident $short:ident $narrow:ident),+ $(,)?) => {
        match ($unit, $width) {
            $(
                ($name, "narrow") => payload::<data::$narrow>($locale),
                ($name, "short") => payload::<data::$short>($locale),
                ($name, _) => payload::<data::$long>($locale),
            )+
            _ => None,
        }
    };
}

type Patterns = data::RelativeTimePatternData<'static>;

/// One marker's patterns in `locale`, or in what it falls back to.
fn payload<M>(locale: &Locale) -> Option<DataPayload<ErasedMarker<Patterns>>>
where
    M: DataMarker<DataStruct = Patterns>,
    Baked: DataProvider<M>,
{
    let locale = DataLocale::from(locale);
    let response: DataResponse<M> = Baked
        .load(DataRequest {
            id: DataIdentifierBorrowed::for_locale(&locale),
            ..Default::default()
        })
        .ok()?;
    Some(response.payload.cast())
}

/// `value` of `unit` ("minute") from now in the locale `tag` at `width`
/// ("long", "short" or "narrow"), as threes of part type, text and, for
/// the number's parts, the unit. With `auto`, a value that has a word of
/// its own ("yesterday") is that word. `codes` are the number format's
/// digit options, as `intlNumber` takes them. `value` is finite.
pub(super) fn relative_time(
    cache: &mut Cache,
    tag: &str,
    unit: &str,
    width: &str,
    auto: bool,
    codes: &[i32],
    value: f64,
) -> Option<Vec<String>> {
    let locale = locale_of(tag);
    let patterns = load!(unit, width, &locale,
        "second": LongSecondRelativeV1 ShortSecondRelativeV1 NarrowSecondRelativeV1,
        "minute": LongMinuteRelativeV1 ShortMinuteRelativeV1 NarrowMinuteRelativeV1,
        "hour": LongHourRelativeV1 ShortHourRelativeV1 NarrowHourRelativeV1,
        "day": LongDayRelativeV1 ShortDayRelativeV1 NarrowDayRelativeV1,
        "week": LongWeekRelativeV1 ShortWeekRelativeV1 NarrowWeekRelativeV1,
        "month": LongMonthRelativeV1 ShortMonthRelativeV1 NarrowMonthRelativeV1,
        "quarter": LongQuarterRelativeV1 ShortQuarterRelativeV1 NarrowQuarterRelativeV1,
        "year": LongYearRelativeV1 ShortYearRelativeV1 NarrowYearRelativeV1,
    )?;
    let patterns = patterns.get();
    // As the reference browser's ICU: a value within half a hundredth of
    // a whole one has its word, though the specification asks for the
    // whole one itself.
    let hundredths = (value * 100.0).round();
    if auto
        && hundredths.abs() <= 200.0
        && hundredths % 100.0 == 0.0
        && let Some(word) = patterns.relatives.get(&((hundredths / 100.0) as i8))
    {
        return Some(vec!["literal".to_owned(), word.to_owned(), String::new()]);
    }
    let size = value.abs();
    let Num::Finite(exact) = finite(size) else {
        return None;
    };
    let rounded = Digits::of(codes).round(&exact);
    let rules = plural_rules(cache, tag, false)?;
    let written = {
        // -0 is of the past, as section 18.5.2 has it.
        let side = if value.is_sign_negative() {
            &patterns.past
        } else {
            &patterns.future
        };
        side.get((&rounded).into(), &rules)
            .interpolate((NUMBER,))
            .write_to_string()
            .into_owned()
    };
    let number = format_number(cache, tag, codes, "", Num::Finite(exact))?;
    let mut out = Vec::new();
    let literal = |out: &mut Vec<String>, text: &str| {
        if !text.is_empty() {
            out.extend(["literal".to_owned(), text.to_owned(), String::new()]);
        }
    };
    // A pattern may leave the number out: "in one hour" for 1.
    let Some((before, after)) = written.split_once(NUMBER) else {
        literal(&mut out, &written);
        return Some(out);
    };
    literal(&mut out, before);
    for [kind, text] in number.as_chunks::<2>().0 {
        out.extend([kind.clone(), text.clone(), unit.to_owned()]);
    }
    literal(&mut out, after);
    Some(out)
}
