# Install a CA certificate into the CURRENT USER Root store without the
# interactive "install this CA?" prompt that certutil / X509Store.Add raise.
# Uses Crypt32 directly (CertOpenSystemStore + CertAddEncodedCertificateToStore).
param(
    [Parameter(Mandatory = $true)][string]$Path
)
$ErrorActionPreference = "Stop"

$src = @'
using System;
using System.Runtime.InteropServices;

public static class UserRootStore {
    [DllImport("crypt32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CertOpenSystemStore(IntPtr hProv, string szSubsystemProtocol);

    [DllImport("crypt32.dll", SetLastError = true)]
    static extern bool CertAddEncodedCertificateToStore(
        IntPtr hCertStore, uint dwCertEncodingType, byte[] pbCertEncoded,
        uint cbCertEncoded, uint dwAddDisposition, out IntPtr ppCertContext);

    [DllImport("crypt32.dll", SetLastError = true)]
    static extern bool CertCloseStore(IntPtr hCertStore, uint dwFlags);

    const uint X509_ASN_ENCODING = 0x00000001;
    const uint CERT_STORE_ADD_REPLACE_EXISTING = 3;
    const uint CERT_STORE_ADD_NEWER = 5;

    public static void Add(byte[] der) {
        IntPtr store = CertOpenSystemStore(IntPtr.Zero, "ROOT");
        if (store == IntPtr.Zero) throw new Exception("CertOpenSystemStore failed: " + Marshal.GetLastWin32Error());
        IntPtr ctx;
        bool ok = CertAddEncodedCertificateToStore(store, X509_ASN_ENCODING, der,
            (uint)der.Length, CERT_STORE_ADD_NEWER, out ctx);
        int err = Marshal.GetLastWin32Error();
        CertCloseStore(store, 0);
        if (!ok) throw new Exception("CertAddEncodedCertificateToStore failed: " + err);
    }
}
'@
Add-Type -TypeDefinition $src -Language CSharp

$der = [System.IO.File]::ReadAllBytes((Resolve-Path $Path))
[UserRootStore]::Add($der)
"added $Path to CurrentUser\Root"