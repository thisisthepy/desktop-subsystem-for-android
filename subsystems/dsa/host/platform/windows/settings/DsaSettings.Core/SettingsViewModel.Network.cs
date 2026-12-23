using System.Globalization;

namespace Dsa.Settings.Core;

/// <summary>The Network page: the root certificates added to this computer that Android
/// trusts. Android's apps reach the network as this computer's own programs, so there is no
/// network of Android's own to show or choose.</summary>
public sealed partial class SettingsViewModel
{
    /// <summary>Whether Android trusts the root certificates a user or an administrator added to
    /// this computer, such as a company's or a security program's. On by default, and on for a
    /// service that does not report it.</summary>
    public bool HostCertificates => _settings?.HostCertificates ?? true;

    /// <summary>The root certificates a user or an administrator added to this computer, which
    /// Android trusts while the switch is on. Those Windows ships are not listed.</summary>
    public IReadOnlyList<CertificateRow> ImportedCertificates =>
        (_settings?.ImportedCertificates ?? Array.Empty<ImportedCertificate>())
            .Select(certificate => new CertificateRow(
                certificate.Subject,
                certificate.Issuer,
                CertificateSourceText(certificate.Source),
                string.Format(CultureInfo.CurrentCulture, _text.Get("Certificate_IssuedBy"), certificate.Issuer),
                certificate.Location is { Length: > 0 } location ? location : null,
                certificate.Sha256))
            .ToList();

    /// <summary>Whether the service found no added root certificate, so the page says so.</summary>
    public bool HasNoImportedCertificates => Loaded && ImportedCertificates.Count == 0;

    /// <summary>The store a certificate was found in, as the page names it. A name a newer
    /// service gives is shown as it is.</summary>
    public string CertificateSourceText(string source) => source switch
    {
        "machine" => _text.Get("Certificate_SourceMachine"),
        "machine_group_policy" => _text.Get("Certificate_SourceMachineGroupPolicy"),
        "machine_enterprise" => _text.Get("Certificate_SourceMachineEnterprise"),
        "user" => _text.Get("Certificate_SourceUser"),
        "user_group_policy" => _text.Get("Certificate_SourceUserGroupPolicy"),
        "admin" => _text.Get("Certificate_SourceAdmin"),
        "system" => _text.Get("Certificate_SourceSystem"),
        _ => source,
    };

    /// <summary>Lets Android trust the added root certificates, or stops it. It applies at once,
    /// so no restart is asked for.</summary>
    public Task SetHostCertificatesAsync(bool on) =>
        on == HostCertificates && Loaded ? Task.CompletedTask : ChangeAsync(() => _service.SetHostCertificatesAsync(on));
}

/// <summary>One added root certificate as the Network page shows it: who it is for, who signed
/// it, the store it was found in, the line naming the issuer, the store's registry path for its
/// tooltip (null when the service gave none), and the fingerprint.</summary>
public sealed record CertificateRow(string Subject, string Issuer, string SourceText, string IssuedByText,
    string? Location, string Sha256);
