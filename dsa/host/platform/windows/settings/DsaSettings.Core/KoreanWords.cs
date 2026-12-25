namespace Dsa.Settings.Core
{
    /// <summary>Keeps Korean words whole when a text wraps. Korean puts spaces between words, as
    /// English does, and a Korean reader expects a line to end only at one: the web does this with
    /// <c>word-break: keep-all</c>. WPF's line breaking has no such option and follows the Unicode
    /// line breaking rules (UAX #14), which allow a break between any two Hangul syllables, so
    /// "이미지" could end one line with "이미" and start the next with "지". A word joiner
    /// (U+2060), which forbids a break and takes no space, between the syllables of each word
    /// leaves the spaces as the only places to break, as keep-all does. The joiner is invisible,
    /// and screen readers skip it.
    ///
    /// Plain C# that builds for .NET Framework as well, so setup compiles the same file in.</summary>
    public static class KoreanWords
    {
        /// <summary>The word joiner, U+2060.</summary>
        public const char Joiner = (char)0x2060;

        private static bool IsWordCharacter(char c) =>
            // Hangul syllables, Hangul jamo and compatibility jamo, then letters and digits, so a
            // word such as "Android에" or "LiteGapps를" stays whole too.
            (c >= (char)0xAC00 && c <= (char)0xD7A3) || (c >= (char)0x1100 && c <= (char)0x11FF)
            || (c >= (char)0x3130 && c <= (char)0x318F) || char.IsLetterOrDigit(c);

        private static bool IsHangul(char c) =>
            (c >= (char)0xAC00 && c <= (char)0xD7A3) || (c >= (char)0x1100 && c <= (char)0x11FF)
            || (c >= (char)0x3130 && c <= (char)0x318F);

        /// <summary><paramref name="text"/> with a word joiner between two characters of a word
        /// when either of them is Hangul. A break is then possible only where the text already
        /// allows one between words: at a space, a line break or punctuation.</summary>
        public static string Keep(string text)
        {
            if (string.IsNullOrEmpty(text))
            {
                return text;
            }
            var result = new System.Text.StringBuilder(text.Length + text.Length / 2);
            for (var i = 0; i < text.Length; i++)
            {
                var c = text[i];
                result.Append(c);
                if (i + 1 < text.Length)
                {
                    var next = text[i + 1];
                    if ((IsHangul(c) || IsHangul(next)) && IsWordCharacter(c) && IsWordCharacter(next))
                    {
                        result.Append(Joiner);
                    }
                }
            }
            return result.ToString();
        }

        /// <summary><paramref name="text"/> without the joiners <see cref="Keep"/> added, for text
        /// that leaves the window: a console, a file or the clipboard.</summary>
        public static string Strip(string text) =>
            string.IsNullOrEmpty(text) ? text : text.Replace(Joiner.ToString(), "");
    }
}
