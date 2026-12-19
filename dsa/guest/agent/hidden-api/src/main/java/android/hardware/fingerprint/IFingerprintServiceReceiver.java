package android.hardware.fingerprint;

import android.os.Binder;
import android.os.IBinder;
import android.os.IInterface;
import android.os.RemoteException;

/**
 * The fingerprint service's callbacks to a client (a oneway AIDL interface, the same eleven
 * methods in Android 16 and 17); declarations only.
 */
public interface IFingerprintServiceReceiver extends IInterface {
    void onEnrollResult(Fingerprint fp, int remaining) throws RemoteException;

    void onAcquired(int acquiredInfo, int vendorCode) throws RemoteException;

    void onAuthenticationSucceeded(Fingerprint fp, int userId, boolean isStrongBiometric) throws RemoteException;

    void onFingerprintDetected(int sensorId, int userId, boolean isStrongBiometric) throws RemoteException;

    void onAuthenticationFailed() throws RemoteException;

    void onError(int error, int vendorCode) throws RemoteException;

    void onRemoved(Fingerprint fp, int remaining) throws RemoteException;

    void onChallengeGenerated(int sensorId, int userId, long challenge) throws RemoteException;

    void onUdfpsPointerDown(int sensorId) throws RemoteException;

    void onUdfpsPointerUp(int sensorId) throws RemoteException;

    void onUdfpsOverlayShown() throws RemoteException;

    abstract class Stub extends Binder implements IFingerprintServiceReceiver {
        public Stub() {
            throw new RuntimeException("Stub!");
        }

        @Override
        public IBinder asBinder() {
            throw new RuntimeException("Stub!");
        }
    }
}
